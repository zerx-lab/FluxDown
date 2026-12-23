import { describe, expect, test } from 'bun:test'
import type { SubscriptionCredentialParams } from '../../lib/rpc'
import { remoteErrorKey } from '../../lib/remoteError'
import { accountError, changeAccount, RemoteDraft } from './remoteDraft'
import { addressChange, addressForm, sourceAddress, validationRequest } from './sourceAddress'

const url = 'sftp://host:2222/资料/'
const form = { ...addressForm(null), url, auth: 'account' as const, username: 'alice', password: 'private' }
const challenge = { id: 'nonce', host: 'host', port: 2222, algorithm: 'ssh-ed25519', fingerprint: 'SHA256:new', previousFingerprint: 'SHA256:old' }

function editor() {
  const calls: SubscriptionCredentialParams[] = []
  const draft = new RemoteDraft(async (params) => {
    calls.push(params)
    if (!('action' in params)) return { credentialRef: 'login' }
    if (params.action === 'probe') return { credentialRef: params.credentialRef, challenge }
    return { credentialRef: params.action === 'confirm' ? 'confirmed' : params.credentialRef }
  })
  return { calls, draft }
}

describe('remote directory credentials', () => {
  test('save without testing prepares credentials only and never serializes the password or discards the committed ref', async () => {
    const { calls, draft } = editor()
    const address = sourceAddress(form, [], true)!
    expect(accountError({ ...form, auth: 'anonymous' }, address)).toBe('rssRemoteAccountRequired')
    expect(accountError({ ...form, username: '  ' }, address)).toBe('rssRemoteAccountRequired')
    const ref = await draft.prepare(form, url)
    const request = validationRequest(form, address, null, ref!)
    expect(JSON.parse(request.providerConfig!)).toEqual({ recursive: false, credentialRef: 'login' })
    expect(JSON.stringify(request).includes(form.password)).toBe(false)
    const saving = draft.commit(async () => request.url)
    draft.invalidate()
    draft.release()
    expect(await saving).toBe(url)
    expect(calls).toEqual([{ url, username: form.username, password: form.password }])
  })

  test('changing accounts requires a fresh password even after switching back and uses protocol-specific feedback', () => {
    for (const scheme of ['ftp', 'ftps', 'dav', 'davs', 'sftp']) {
      const original = { ...form, url: `${scheme}://host/`, recursive: true }
      const address = sourceAddress(original, [], true)!
      const next = { ...original, ...changeAccount('bob') }
      const back = { ...next, ...changeAccount(form.username) }
      expect(next).toMatchObject({ username: 'bob', password: '', credentialRef: '', recursive: false })
      const message = scheme === 'sftp' ? 'rssRemoteAccountRequired' : 'rssFtpCredentialsRequired'
      expect(accountError(next, address)).toBe(message)
      expect(accountError(back, address)).toBe(message)
      expect(accountError({ ...next, password: 'new' }, address)).toBeNull()
    }
  })

  test('replacing a saved account binds the new login to the existing source before key confirmation', async () => {
    const { calls, draft } = editor()
    const sourceId = 'existing-source'
    const ref = (await draft.prepare(form, url, sourceId))!
    const revision = draft.revision
    const probe = await draft.handshake(url, ref)
    const confirmed = await draft.handshake(url, ref, { ...probe!.challenge!, revision })
    const source = { sourceId, providerId: 'fluxdown.sftp', url, providerConfig: '{"credentialRef":"old"}' }
    const request = validationRequest(form, sourceAddress(form, [], true)!, source, confirmed!.credentialRef)
    await draft.commit(async () => request)
    draft.release()
    expect(calls).toEqual([
      { url, username: form.username, password: form.password, sourceId },
      { action: 'probe', url, credentialRef: ref, revision },
      { action: 'confirm', url, credentialRef: ref, revision, challengeId: challenge.id },
      { action: 'discard', url, credentialRef: ref },
    ])
    expect(request.sourceId).toBe(sourceId)
    expect(JSON.parse(request.providerConfig!).credentialRef).toBe('confirmed')
  })

  test('only explicit confirmation replaces the prepared login; failed save and cancel dispose of both drafts', async () => {
    const { calls, draft } = editor()
    const ref = (await draft.prepare(form, url))!
    const revision = draft.revision
    const probe = await draft.handshake(url, ref)
    expect(probe?.challenge).toEqual(challenge)
    expect(calls.slice(1)).toEqual([{ action: 'probe', url, credentialRef: ref, revision }])
    const result = await draft.handshake(url, ref, { ...challenge, revision })
    expect(result?.credentialRef).toBe('confirmed')
    const conflict = new Error('conflict')
    expect(await draft.commit(async () => { throw conflict }).catch((error: unknown) => error)).toBe(conflict)
    draft.release()
    expect(calls.slice(2)).toEqual([
      { action: 'confirm', url, credentialRef: ref, challengeId: challenge.id, revision },
      { action: 'discard', url, credentialRef: ref },
      { action: 'discard', url, credentialRef: 'confirmed' },
    ])
  })

  test('an old editor challenge cannot be confirmed from a new editor with the same source', async () => {
    const first = editor()
    const second = editor()
    expect(await second.draft.handshake(url, 'saved', { ...challenge, revision: first.draft.revision })).toBeNull()
    expect(second.calls).toEqual([])
  })

  test('stale prepare and confirm replies are discarded, but never an existing source credential', async () => {
    const { calls, draft } = editor()
    const preparing = draft.prepare(form, url)
    draft.invalidate()
    expect(await preparing).toBeNull()
    const revision = draft.revision
    const confirming = draft.handshake(url, 'saved', { ...challenge, revision })
    draft.invalidate()
    expect(await confirming).toBeNull()
    expect(await draft.handshake(url, 'saved', { ...challenge, revision })).toBeNull()
    draft.release()
    expect(calls.slice(1)).toEqual([
      { action: 'discard', url, credentialRef: 'login' },
      { action: 'confirm', url, credentialRef: 'saved', challengeId: challenge.id, revision },
      { action: 'discard', url, credentialRef: 'confirmed' },
    ])
  })

  test('a save failure after navigation cleans its detached draft instead of reviving it', async () => {
    const { calls, draft } = editor()
    await draft.prepare(form, url)
    let reject!: (error: Error) => void
    const promise = new Promise<never>((_, fail) => { reject = fail })
    const saved = draft.commit(() => promise).catch((error: unknown) => error)
    draft.invalidate()
    draft.release()
    const denied = new Error('denied')
    reject(denied)
    expect(await saved).toBe(denied)
    expect(calls.at(-1)).toEqual({ action: 'discard', url, credentialRef: 'login' })
  })

  test('anonymous DAV and retained references never mint or discard new logins', async () => {
    const { draft, calls } = editor()
    const dav = { ...form, ...addressChange(form, 'davs://host/files/') }
    expect(accountError(dav, sourceAddress(dav, [], true)!)).toBeNull()
    expect(await draft.prepare(dav, dav.url)).toBe('')
    expect(await draft.prepare({ ...form, auth: 'stored', credentialRef: 'saved' }, url)).toBe('saved')
    draft.release()
    expect(calls).toEqual([])
  })

  test('unknown host errors cannot become a translation key or leak server details', () => {
    expect(remoteErrorKey('remoteExpired')).toBe('remoteErrorExpired')
    expect(remoteErrorKey('sftpHostKeyChanged')).toBe('remoteErrorHostKeyChanged')
    expect(remoteErrorKey('remoteAuth: secret')).toBeUndefined()
    expect(remoteErrorKey('__proto__')).toBeUndefined()
  })
})
