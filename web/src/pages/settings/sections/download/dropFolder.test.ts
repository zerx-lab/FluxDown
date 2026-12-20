import { describe, expect, test } from 'bun:test'
import { RpcError, transportError } from '../../../../lib/rpc/error'
import { actionFeedback, btControls, dropFolderConnection, dropFolderError, sourceLabel, splitResults, updateDropFolder } from './dropFolder'
import { translate } from '../../../../i18n/catalog'

const en = (key: string, params?: Record<string, string | number>) => translate('en', key, params)
const active = { enabled: true, btEnabled: true, rulesEnabled: true, issue: '' }

describe('drop folder controls', () => {
  test('the gateway can stay ready across a daemon disconnect and reconnect', () => {
    const connection = { phase: 'ready' } as const
    const snapshot = { daemonConnected: true }
    expect(dropFolderConnection({ connection, snapshot })).toBe('ready')
    expect(dropFolderConnection({ connection, snapshot: { daemonConnected: false } })).toBe('offline')
    expect(dropFolderConnection({ connection, snapshot })).toBe('ready')
    expect(dropFolderConnection({ connection: { phase: 'reconnecting' }, snapshot })).toBe('hidden')
    expect(dropFolderConnection({ connection, snapshot: null })).toBe('hidden')
  })

  test('accepting a rescan does not predict its scan ID or poll the previous round', async () => {
    const previous = { scanId: 12, scanning: false }
    const response = await updateDropFolder(async () => previous, async () => { throw new Error('unexpected poll') })
    expect(response).toEqual({ status: previous, error: '' })
    expect(actionFeedback(en, { kind: 'rescan' }, response.error)).toBe(en('dropFolderAccepted'))
  })

  test('turning off the rules allows revocation but neither new consent nor retry', () => {
    const paused = { ...active, rulesEnabled: false }
    expect(btControls(paused, true)).toEqual({ canToggleMaster: true, canToggle: true, canRetry: false })
    expect(btControls({ ...paused, btEnabled: false }, true).canToggle).toBe(false)
    expect(btControls({ ...active, enabled: false, btEnabled: false }, true).canToggle).toBe(false)
    expect(btControls(active, true).canRetry).toBe(true)
  })

  test('the global BT switch also gates new consent and retry, not revocation', () => {
    expect(btControls(active, false)).toEqual({ canToggleMaster: true, canToggle: true, canRetry: false })
    expect(btControls({ ...active, btEnabled: false }, false).canToggle).toBe(false)
  })

  test('directory errors block new grants and retries but leave both revocation controls available', () => {
    for (const issue of ['permission', 'identity', 'invalid', 'failed']) {
      const broken = { ...active, issue }
      expect(btControls(broken, true)).toEqual({ canToggleMaster: true, canToggle: true, canRetry: false })
      expect(btControls({ ...broken, btEnabled: false }, true).canToggle).toBe(false)
      expect(btControls({ ...broken, enabled: false, btEnabled: false }, true).canToggleMaster).toBe(false)
    }
    expect(btControls({ ...active, issue: 'watch' }, true).canRetry).toBe(true)
  })

  test('source labels never invent a line for torrents or an identity for legacy rejections', () => {
    expect(sourceLabel(en, { line: 7 })).toBe('')
    expect(sourceLabel(en, { file: '', line: 0 })).toBe('')
    expect(sourceLabel(en, { file: 'ff20', line: 0 })).toBe(en('dropFolderFile', { file: 'ff20' }))
    expect(sourceLabel(en, { file: 'ff20', line: 7 })).toBe(en('dropFolderLine', { file: 'ff20', line: 7 }))
  })

  test('mixed results keep all non-success and unknown outcomes in view', () => {
    const results = ['duplicate', 'incomplete', 'invalid', 'created', 'new_reason'].map((code, line) => ({ file: 'a1', line, code }))
    const { attention, routine } = splitResults(results)
    expect(attention.map(item => item.line)).toEqual([1, 2, 4])
    expect(routine.map(item => item.line)).toEqual([0, 3])
  })

  test('only a retry names the selected task, even if the readback reports a conflict', () => {
    const retry = { kind: 'retry', taskId: 'a789bcde-1000-4000-8000-000000000001', revision: 2, generation: 3 } as const
    expect(actionFeedback(en, retry, '').includes(retry.taskId)).toBe(true)
    const conflict = actionFeedback(en, retry, 'dropFolderCode_conflict')
    expect(conflict.includes(retry.taskId)).toBe(true)
    expect(conflict.includes(en('dropFolderCode_conflict'))).toBe(true)
    expect(actionFeedback(en, { kind: 'master', enabled: false, generation: 3 }, '')).toBe(en('dropFolderDisabledDone'))
  })

  test('legacy method errors and transport failures have separate user actions', () => {
    expect(dropFolderError(new RpcError({ code: -32601, message: '' }))).toBe('dropFolderCode_unsupported')
    expect(dropFolderError(new RpcError({ code: -32000, message: '', data: { code: 'unsupported', retryable: false } }))).toBe('dropFolderCode_unsupported')
    expect(dropFolderError(new RpcError({ code: -32000, message: '', data: { code: 'unauthorized', retryable: false } }))).toBe('dropFolderUnauthorized')
    expect(dropFolderError(transportError('', 'unavailable', 'notSent'))).toBe('dropFolderOffline')
  })

  test('a lost retry receipt reads back the new decision without resubmitting the task', async () => {
    let revision = 3
    const response = await updateDropFolder(async () => {
      revision++
      throw transportError('', 'timeout', 'receiptLost')
    }, async () => ({ revision }))
    expect(response).toEqual({ status: { revision: 4 }, error: 'dropFolderTimeout' })
  })

  test('a stale switch request reloads the current generation without pretending the change succeeded', async () => {
    const conflict = new RpcError({ code: -32000, message: '', data: { code: 'conflict', retryable: true } })
    const response = await updateDropFolder(() => Promise.reject(conflict), async () => ({ generation: 9, enabled: false }))
    expect(response).toEqual({ status: { generation: 9, enabled: false }, error: 'dropFolderCode_conflict' })
  })
})
