import type { SubscriptionCredentialParams, SubscriptionCredentialResult, SubscriptionHostChallenge } from '../../lib/rpc'
import { SFTP_PROVIDER_ID } from './provider'
import type { AddressForm, SourceAddress } from './sourceAddress'

type CredentialRpc = (params: SubscriptionCredentialParams) => Promise<SubscriptionCredentialResult>
type Reference = { url: string; credentialRef: string }
export type PendingHost = SubscriptionHostChallenge & { revision: string }

const remoteCodes: Record<string, string> = {
  remoteExpired: 'remoteErrorExpired',
  remoteChallengeExpired: 'remoteErrorChallengeExpired',
  sftpHostKeyRequired: 'remoteErrorHostKeyRequired',
  sftpHostKeyChanged: 'remoteErrorHostKeyChanged',
  remoteAuth: 'remoteErrorAuth',
  remoteConnection: 'remoteErrorConnection',
  remoteTls: 'remoteErrorTls',
  remoteChanged: 'remoteErrorChanged',
  remoteUnsafe: 'remoteErrorUnsafe',
  remoteLimit: 'remoteErrorLimit',
  remoteTimeout: 'remoteErrorTimeout',
}

export function remoteErrorKey(code?: string) {
  return code && Object.hasOwn(remoteCodes, code) ? remoteCodes[code] : undefined
}

export function accountError(form: AddressForm, address: SourceAddress) {
  const sftp = address.providerId === SFTP_PROVIDER_ID
  if (form.auth === 'stored') return form.credentialRef ? null : 'remoteErrorExpired'
  if (form.auth === 'anonymous' ? !sftp : form.username.trim() && form.password) return null
  return sftp ? 'rssRemoteAccountRequired' : 'rssFtpCredentialsRequired'
}

export function changeAccount(username: string): Partial<AddressForm> {
  return { username, password: '', credentialRef: '', recursive: false }
}

let nextDraft = 0

/** Owns only references created by this editor. A save in flight owns its reference until it settles. */
export class RemoteDraft {
  private temporary?: Reference
  private readonly call: CredentialRpc
  private generation = 0
  private readonly session = `${Date.now()}:${++nextDraft}`

  constructor(call: CredentialRpc) {
    this.call = call
  }

  get revision() { return `${this.session}:${this.generation}` }

  invalidate() { this.generation++ }

  private discard(ref: Reference) {
    // The host also expires drafts, including when navigation has closed the RPC transport.
    void this.call({ action: 'discard', ...ref }).catch(() => console.warn('Could not discard subscription credentials'))
  }

  release() {
    if (this.temporary) this.discard(this.temporary)
    this.temporary = undefined
  }

  private adopt(ref: Reference, revision: string) {
    if (!ref.credentialRef) throw new Error('remoteExpired')
    if (revision !== this.revision) {
      this.discard(ref)
      return false
    }
    if (this.temporary?.credentialRef !== ref.credentialRef) this.release()
    this.temporary = ref
    return true
  }

  async prepare(form: AddressForm, url: string, sourceId?: string): Promise<string | null> {
    if (form.auth === 'anonymous') return ''
    if (form.auth === 'stored') return form.credentialRef
    const revision = this.revision
    const { credentialRef } = await this.call({ url, username: form.username, password: form.password, ...(sourceId && { sourceId }) })
    return this.adopt({ url, credentialRef }, revision) ? credentialRef : null
  }

  async handshake(url: string, credentialRef: string, pending?: PendingHost): Promise<SubscriptionCredentialResult | null> {
    const revision = this.revision
    if (pending && pending.revision !== revision) return null
    const result = await this.call(pending
      ? { action: 'confirm', url, credentialRef, revision, challengeId: pending.id }
      : { action: 'probe', url, credentialRef, revision })
    if (pending && result.credentialRef !== credentialRef && !this.adopt({ url, credentialRef: result.credentialRef }, revision)) return null
    return revision === this.revision ? result : null
  }

  async commit<T>(save: () => Promise<T>): Promise<T> {
    const revision = this.revision
    const ref = this.temporary
    this.temporary = undefined
    try {
      return await save()
    } catch (error) {
      if (ref) this.adopt(ref, revision)
      throw error
    }
  }
}
