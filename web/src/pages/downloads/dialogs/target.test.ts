import { describe, expect, test } from 'bun:test'
import { RpcError, transportError } from '../../../lib/rpc/error'
import type { CloudDevice, LinkDeviceInfo, PendingCaptureDto } from '../../../lib/rpc'
import { editUrlDraft, literalUrlDraft, parseManualInput } from './model'
import {
  buildRemoteTargets,
  captureAllowsRemote,
  captureGroup,
  checkRemoteSaveDir,
  confirmedCaptureReoffers,
  dispatchRoute,
  dispatchSequentially,
  findUnavailableCapture,
  inferCaptureTarget,
  LOCAL_TARGET,
  linkDispatchParams,
  localCaptureSaveDir,
  needsCaptureTargetOverride,
  reconcileCaptureBindings,
  remoteDispatchParams,
  remoteTargetOptionValue,
  resolveDownloadTarget,
  resolveDraftDownloadTarget,
  resolveTargetValue,
} from './target'
import { mergeDevices } from '../model/devices'

function link(over: Partial<LinkDeviceInfo>): LinkDeviceInfo {
  return { fingerprint: 'fp', name: 'Phone', online: true, pairedAt: 0, lastSeenAt: 0, revoked: false, ...over }
}

function cloud(over: Partial<CloudDevice>): CloudDevice {
  return {
    id: 'row',
    deviceId: 'dev',
    name: 'n',
    platform: null,
    createdAt: '',
    lastSeenAt: '',
    lastIp: null,
    appVersion: null,
    isOnline: false,
    isCurrent: false,
    ...over,
  }
}

function capture(over: Partial<PendingCaptureDto>): PendingCaptureDto {
  return {
    transactionId: 'a', url: 'https://host.test/a.zip', fileName: '',
    createdAtUnixMs: 0, fileSize: 0, referrer: '', saveDir: '', hasCookies: false, headerNames: [],
    ...over,
  }
}

test('routed captures stay bound to their live paired alias and keep browser context local', () => {
  const targets = buildRemoteTargets([cloud({ deviceId: 'dev' })],
    [link({ cloudDeviceId: 'dev' })], { cloud: true, local: true })
  const target = targets[0]!
  const capture: PendingCaptureDto = {
    transactionId: 'capture', url: 'https://host.test/a.zip', fileName: '',
    createdAtUnixMs: 0, fileSize: 1048576, referrer: '', saveDir: '',
    hasCookies: false, headerNames: [], suggestedTarget: 'link:fp',
  }
  expect(captureAllowsRemote(capture, target, targets)).toBe(true)
  const removed = buildRemoteTargets([cloud({ deviceId: 'dev' })], [], { cloud: true, local: true })
  expect(captureAllowsRemote(capture, removed[0]!, removed)).toBe(false)
  expect(captureAllowsRemote(capture, removed[0]!, removed, true)).toBe(true)
  expect(captureAllowsRemote({ ...capture, hasCookies: true }, target, targets)).toBe(false)
  expect(captureAllowsRemote({ ...capture, headerNames: ['Authorization'] }, target, targets)).toBe(false)
  expect(captureAllowsRemote({ ...capture, routingError: 'captureRoutingContextRequired' }, target, targets)).toBe(false)
})

test('capture dialogs defer different rule destinations without taking over manual links', () => {
  const base = capture({})
  const a = { ...base, suggestedTarget: 'cloud:a' }
  const b = { ...base, transactionId: 'b', suggestedTarget: 'cloud:b' }
  const plain = { ...base, transactionId: 'plain' }
  expect(captureGroup([a, b, plain], [], true)).toEqual([a])
  expect(captureGroup([b, plain], [a], false)).toEqual([])
  expect(captureGroup([b, plain], [], false)).toEqual([plain])
  expect(captureGroup([b, plain], [], true)).toEqual([b])
})

test('keeps the inferred destination when any retained capture still suggests it', () => {
  const first = capture({ suggestedTarget: 'cloud:a' })
  const second = capture({ transactionId: 'b', url: 'https://host.test/b.zip', suggestedTarget: 'cloud:a' })
  const manual = { url: 'https://host.test/manual.zip' }

  expect(inferCaptureTarget(undefined, [first, second], [first, second])).toBe('cloud:a')
  expect(inferCaptureTarget(undefined, [first, second], [second])).toBe('cloud:a')
  expect(inferCaptureTarget(undefined, [second], [second])).toBe('cloud:a')
  expect(inferCaptureTarget(undefined, [second], [manual])).toBeUndefined()
  expect(inferCaptureTarget(undefined, [], [second])).toBeUndefined()
  expect(inferCaptureTarget(LOCAL_TARGET, [second], [second])).toBeUndefined()
  expect(inferCaptureTarget('cloud:other', [second], [second])).toBeUndefined()
})

test('confirming the merged device for a mixed draft keeps the exact paired target', () => {
  const captured = capture({ suggestedTarget: 'link:fp' })
  const devices = [cloud({ deviceId: 'dev' })]
  const targets = buildRemoteTargets(devices, [link({ cloudDeviceId: 'dev' })], { cloud: true, local: true })
  const mixed = [captured, { url: 'https://host.test/manual.zip' }]
  const untouched = resolveDraftDownloadTarget(undefined, [captured], mixed, targets)
  expect(untouched.routingTargetWarning).toBe('captureRoutingConfirmTarget')
  expect(resolveDraftDownloadTarget(undefined, [captured], [captured], targets).routingTargetWarning).toBeUndefined()
  expect(untouched.target).toBe(targets[0]!)
  const displayedOption = remoteTargetOptionValue(targets[0]!, untouched)
  expect(untouched.pickerValue).not.toBe(displayedOption)

  const confirmed = resolveDraftDownloadTarget(displayedOption, [captured], mixed, targets)
  expect(confirmed.pickerValue).toBe('link:fp')
  expect(confirmed.targetValue).toBe('link:fp')
  expect(confirmed.routingTargetWarning).toBeUndefined()

  const withoutPairing = buildRemoteTargets(devices, [], { cloud: true, local: true })
  expect(resolveDraftDownloadTarget(undefined, [captured], mixed, withoutPairing).routingTargetWarning)
    .toBe('captureRoutingTargetUnavailable')
})

test('a vanished explicit destination stays selected until the user switches to local', () => {
  const targets = buildRemoteTargets([cloud({ deviceId: 'dev' })],
    [link({ cloudDeviceId: 'dev' })], { cloud: true, local: true })
  expect(resolveDownloadTarget('link:fp', targets)).toEqual({
    target: targets[0], remoteSelected: true, targetUnavailable: false,
  })
  const remaining = buildRemoteTargets([cloud({ deviceId: 'dev' })], [], { cloud: true, local: true })
  expect(resolveDownloadTarget('link:fp', remaining)).toEqual({
    target: null, remoteSelected: true, targetUnavailable: true,
  })
  expect(resolveDownloadTarget(LOCAL_TARGET, remaining)).toEqual({
    target: null, remoteSelected: false, targetUnavailable: false,
  })
})

test('a rule with no available device ID requires choosing the server or another device', () => {
  const missing = capture({ routingError: 'captureRoutingTargetUnavailable' })
  const links = [{ url: missing.url }]
  expect(needsCaptureTargetOverride(undefined, [missing], links)).toBe(true)
  expect(needsCaptureTargetOverride(LOCAL_TARGET, [missing], links)).toBe(false)
  expect(needsCaptureTargetOverride('cloud:another', [missing], links)).toBe(false)
  expect(needsCaptureTargetOverride(undefined, [missing], [])).toBe(false)
})

test('a refused command capture retries its exact nested-magnet URL with the original binding', async () => {
  const original = capture({ url: 'https://host.test/file.zip?next=magnet:?example', suggestedTarget: 'cloud:dev' })
  const replacement = { ...original, transactionId: 'replacement' }
  const command = parseManualInput(`aria2c -o retry.zip '${original.url}'`)
  const refused = transportError('destination refused', 'unavailable')
  const summary = await dispatchSequentially(command.entries, async () => {
    throw refused
  }, new AbortController().signal, () => {})
  const draft = literalUrlDraft([...summary.failed.map(({ item }) => item), ...summary.unsent])
  const edited = editUrlDraft(draft, `${draft.text}\n# keep for retry`)
  const retry = parseManualInput(edited.text, edited.literalUrls).entries
  expect(retry).toEqual([{ url: original.url, fileName: 'retry.zip', checksum: '' }])
  const { bound, fresh } = reconcileCaptureBindings([original], [original, replacement], retry, false, new Set([original.transactionId]))
  expect(bound).toEqual([original])
  expect(fresh).toEqual([])
  expect(bound.find((item) => item.url === retry[0]?.url)?.transactionId).toBe(original.transactionId)
  expect(findUnavailableCapture([original], [original], retry)).toBeUndefined()
  expect(findUnavailableCapture([original], [], retry)).toBe(original)
  expect(findUnavailableCapture([original], [replacement], retry)).toBe(original)
  expect(inferCaptureTarget(undefined, [original], retry)).toBe('cloud:dev')
  expect(findUnavailableCapture([original], [original, replacement], retry)).toBeUndefined()
  expect(findUnavailableCapture([original], [replacement], [{ url: 'https://host.test/manual.zip' }])).toBeUndefined()
})

test('same-URL captures in one snapshot are reviewed in successive dialogs', () => {
  const first = capture({ suggestedTarget: 'cloud:dev' })
  const second = { ...first, transactionId: 'second' }
  const snapshot = [first, second]
  const initial = reconcileCaptureBindings([], snapshot, [], true, new Set())
  expect(initial.fresh).toEqual([first])
  const shown = new Set(initial.fresh.map((item) => item.transactionId))
  expect(reconcileCaptureBindings(initial.fresh, snapshot, [first], false, shown).fresh).toEqual([])
  // The next dialog can open before the agent's snapshot removes the first capture.
  expect(reconcileCaptureBindings([], snapshot, [], true, shown).fresh).toEqual([second])
})

test('removing a stale row releases its URL and its routing group', () => {
  const original = capture({ suggestedTarget: 'cloud:dev' })
  const sameUrl = capture({ transactionId: 'next', suggestedTarget: 'cloud:other' })
  const differentUrl = capture({
    transactionId: 'different', url: 'https://host.test/b.zip', suggestedTarget: 'cloud:other',
  })
  const pending = [sameUrl, differentUrl]
  const shown = new Set([original.transactionId])
  const before = reconcileCaptureBindings([original], pending, [{ url: original.url }], false, shown)
  expect(before.bound).toEqual([original])
  expect(before.fresh).toEqual([])
  const overflow = reconcileCaptureBindings(before.bound, pending, undefined, false, shown)
  expect(overflow.bound).toEqual([original])
  expect(overflow.fresh).toEqual([])

  const after = reconcileCaptureBindings(before.bound, pending, [], true, shown)
  expect(after.bound).toEqual([])
  expect(after.fresh).toEqual([sameUrl, differentUrl])
  expect(findUnavailableCapture(after.fresh, pending, [sameUrl, differentUrl])).toBeUndefined()
  expect(inferCaptureTarget(undefined, after.fresh, [sameUrl, differentUrl])).toBe('cloud:other')
})

test('lost replies reoffer only the same IDs that the Agent currently offers', () => {
  const unconfirmed = capture({ transactionId: 'original' })
  const unrelated = capture({ transactionId: 'replacement' })
  const waiting = new Set([unconfirmed.transactionId])
  expect(confirmedCaptureReoffers(waiting, [unconfirmed], [])).toEqual([])
  expect(confirmedCaptureReoffers(waiting, [unconfirmed], [unrelated])).toEqual([])
  expect(confirmedCaptureReoffers(waiting, [], [unconfirmed])).toEqual([])
  expect(confirmedCaptureReoffers(waiting, [unconfirmed, unrelated], [unconfirmed, unrelated]))
    .toEqual(['original'])
})

test('a local capture batch uses the form directory only when missing or overridden', () => {
  const captures = [capture({ saveDir: '/first' }), capture({ saveDir: '/second' }), capture({ saveDir: '' }), capture({ saveDir: '  ' })]
  const fallback = '/remembered'
  expect(captures.map((item) => localCaptureSaveDir(item, fallback, undefined))).toEqual(['/first', '/second', fallback, fallback])
  expect(captures.map((item) => localCaptureSaveDir(item, fallback, '/chosen'))).toEqual(['/chosen', '/chosen', '/chosen', '/chosen'])
  expect(localCaptureSaveDir(captures[0]!, fallback, '')).toBe('')
})

test('a remembered mode ignores a category prefill but preserves the same explicit path', () => {
  const category = capture({ saveDir: '/category', saveDirIsCategory: true })
  const explicit = { ...category, saveDirIsCategory: false }
  expect(localCaptureSaveDir(category, '/remembered', undefined, false)).toBe('/remembered')
  expect(localCaptureSaveDir(explicit, '/remembered', undefined, false)).toBe('/category')
})

describe('远端保存目录校验', () => {
  test('空目录 = 目标默认目录，任何风格都合法', () => {
    expect(checkRemoteSaveDir('  ', 'windows')).toBe('ok')
    expect(checkRemoteSaveDir('', 'posix')).toBe('ok')
  })

  test('按目标路径风格判定绝对路径，而非本机风格', () => {
    expect(checkRemoteSaveDir('D:\\dl', 'windows')).toBe('ok')
    expect(checkRemoteSaveDir('\\\\nas\\share', 'windows')).toBe('ok')
    expect(checkRemoteSaveDir('/home/a', 'windows')).toBe('notAbsolute')
    expect(checkRemoteSaveDir('/home/a', 'posix')).toBe('ok')
    expect(checkRemoteSaveDir('D:\\dl', 'posix')).toBe('notAbsolute')
    expect(checkRemoteSaveDir('relative/dir', 'posix')).toBe('notAbsolute')
  })

  test('风格未知无法本地判定，放行给 agent', () => {
    expect(checkRemoteSaveDir('whatever', null)).toBe('ok')
    expect(checkRemoteSaveDir('whatever', 'unknown')).toBe('ok')
  })
})

describe('下发参数', () => {
  test('空目录省略 saveDir；空文件名省略 fileName', () => {
    expect(remoteDispatchParams('d', { url: 'http://x/a', fileName: ' ' }, '')).toEqual({ toDevice: 'd', url: 'http://x/a' })
    expect(remoteDispatchParams('d', { url: 'u', fileName: 'a.bin' }, ' /dl ')).toEqual({
      toDevice: 'd',
      url: 'u',
      fileName: 'a.bin',
      saveDir: '/dl',
    })
    expect(linkDispatchParams('fp', { url: 'u' }, '')).toEqual({ fingerprint: 'fp', url: 'u' })
  })
})

describe('目标列表', () => {
  test('云设备去掉本机，路径风格未上报时按平台推断', () => {
    const linked: LinkDeviceInfo[] = [
      link({ platform: 'android', defaultSaveDir: '/sdcard' }),
    ]
    const targets = buildRemoteTargets(
      [
        cloud({ deviceId: 'me', isCurrent: true }),
        cloud({ deviceId: 'pc', name: 'PC', platform: 'windows', isOnline: true, defaultSaveDir: 'C:\\Dl' }),
        cloud({ deviceId: 'x', platform: 'weird', pathStyle: 'posix' }),
      ],
      linked,
      { cloud: true, local: true },
    )
    expect(targets.map((target) => target.value)).toEqual(['cloud:pc', 'cloud:x', 'link:fp'])
    expect([targets[0]?.pathStyle, targets[0]?.defaultSaveDir, targets[0]?.online]).toEqual(['windows', 'C:\\Dl', true])
    expect(targets[1]?.pathStyle).toBe('posix')
    expect([targets[2]?.pathStyle, targets[2]?.defaultSaveDir]).toEqual(['posix', '/sdcard'])
  })

  test('cloud disconnection hides stale presence without hiding dispatch targets or LAN presence', () => {
    const linked: LinkDeviceInfo[] = [link({})]
    const cloudDevices = [cloud({ isOnline: true })]
    const targets = buildRemoteTargets(cloudDevices, linked, { cloud: false, local: true })
    expect(targets.map((target) => target.online)).toEqual([null, true])
    expect(targets.map((target) => target.value)).toEqual(['cloud:dev', 'link:fp'])
    expect(buildRemoteTargets(cloudDevices, linked, { cloud: false, local: false }).map((target) => target.online))
      .toEqual([null, null])
  })

  const presence = { cloud: true, local: true }

  test('cloudDeviceId 命中云条目 → 挂接，不单独成条；显示云名，云优先目录', () => {
    const cloudDevices = [cloud({ deviceId: 'pc', name: 'PC', isOnline: false })]
    const linked = [link({ cloudDeviceId: 'pc', online: true, defaultSaveDir: '/x' })]
    const entries = mergeDevices(cloudDevices, linked, presence)
    expect(entries).toHaveLength(1)
    expect(entries[0]).toMatchObject({ id: 'pc', kind: 'cloud', name: 'PC', online: true, linkFingerprint: 'fp', linkOnline: true, defaultSaveDir: '/x' })
  })

  test('挂接在线组合：任一在线 → 在线；否则任一未知 → 未知；否则离线', () => {
    const cloudDevices = [cloud({ deviceId: 'pc', name: 'PC', isOnline: false })]
    const linked = [link({ cloudDeviceId: 'pc', online: false })]
    expect(mergeDevices(cloudDevices, linked, presence)[0]?.online).toBe(false)
    expect(mergeDevices(cloudDevices, linked, { cloud: false, local: true })[0]?.online).toBeNull()
    expect(mergeDevices([cloud({ deviceId: 'pc', name: 'PC', isOnline: true })], linked, { cloud: true, local: false })[0]?.online).toBe(true)
  })

  test('cloudDeviceId 无对应云条目 / 云条目已挂接 → 独立直连；revoked 排除', () => {
    const cloudDevices = [cloud({ deviceId: 'pc', name: 'PC' })]
    const linked = [
      link({ fingerprint: 'a', name: 'A', cloudDeviceId: 'pc' }),
      link({ fingerprint: 'b', name: 'B', cloudDeviceId: 'pc' }),
      link({ fingerprint: 'c', name: 'C', cloudDeviceId: 'zzz' }),
      link({ fingerprint: 'd', name: 'D', revoked: true }),
    ]
    const targets = buildRemoteTargets(cloudDevices, linked, presence)
    expect(targets.map((target) => target.value)).toEqual(['cloud:pc', 'link:b', 'link:c'])
    expect(targets[0]?.linkFingerprint).toBe('a')
  })

  test('合并后整表同名消歧：云 id / 指纹短码', () => {
    const cloudDevices = [cloud({ deviceId: 'dev-AAAA1111', name: 'PC' })]
    const linked = [link({ fingerprint: 'fp-bbbb2222', name: ' pc ' }), link({ fingerprint: 'fp-cc', name: '' })]
    expect(mergeDevices(cloudDevices, linked, presence).map((entry) => entry.name)).toEqual(['PC · 1111', 'pc · 2222', 'fpcc'])
  })

  test('下发路由：独立直连 / 挂接且直连在线走 link，否则走云', () => {
    const cloudDevices = [cloud({ deviceId: 'pc', name: 'PC' })]
    const attachedOnline = buildRemoteTargets(cloudDevices, [link({ cloudDeviceId: 'pc', online: true })], presence)[0]
    const attachedOffline = buildRemoteTargets(cloudDevices, [link({ cloudDeviceId: 'pc', online: false })], presence)[0]
    const standalone = buildRemoteTargets([], [link({})], presence)[0]
    expect(attachedOnline && dispatchRoute(attachedOnline)).toEqual({ via: 'link', fingerprint: 'fp' })
    expect(attachedOffline && dispatchRoute(attachedOffline)).toEqual({ via: 'cloud' })
    expect(attachedOffline && dispatchRoute(attachedOffline, 'link:fp')).toEqual({ via: 'link', fingerprint: 'fp' })
    expect(standalone && dispatchRoute(standalone)).toEqual({ via: 'link', fingerprint: 'fp' })
  })

  test('a batch with a routed capture uses the selected transport even if its cloud device has an online link', () => {
    const targets = buildRemoteTargets([cloud({ deviceId: 'dev' })],
      [link({ cloudDeviceId: 'dev' })], presence)
    const target = targets[0]!
    expect(dispatchRoute(target, 'cloud:dev', true)).toEqual({ via: 'cloud' })
    expect(dispatchRoute(target, 'link:fp', true)).toEqual({ via: 'link', fingerprint: 'fp' })
  })

  test('持久化 link:<fp> 已挂接 → 解析为云条目', () => {
    const targets = buildRemoteTargets([cloud({ deviceId: 'pc', name: 'PC' })], [link({ cloudDeviceId: 'pc' })], presence)
    expect(resolveTargetValue('link:fp', targets)?.value).toBe('cloud:pc')
    expect(resolveTargetValue('link:nope', targets)).toBeNull()
  })

  test('其他设备 = 云条目（含挂接）在前 + 独立直连在后；独立直连保留 kind=link 与指纹 id', () => {
    const entries = mergeDevices([cloud({ deviceId: 'pc', name: 'PC' })], [link({ cloudDeviceId: 'pc' }), link({ fingerprint: 'solo', name: 'Solo' })], presence)
    expect(entries.map((entry) => [entry.id, entry.kind])).toEqual([['pc', 'cloud'], ['solo', 'link']])
    expect(entries[1]).toMatchObject({ linkFingerprint: 'solo', linkOnline: true })
  })

  test('仅有独立直连、无云设备时也计入其他设备总数；revoked 不计', () => {
    expect(mergeDevices([], [link({ fingerprint: 'solo' })], presence)).toHaveLength(1)
    expect(mergeDevices([], [link({ revoked: true })], presence)).toHaveLength(0)
    expect(mergeDevices([cloud({ deviceId: 'me', isCurrent: true })], [], presence)).toHaveLength(0)
  })

  test('dispatches a large range in order without queueing against an in-flight request', async () => {
    const urls = Array.from({ length: 600 }, (_, index) => `https://example.com/${index}.zip`)
    const seen: string[] = []
    const failure = new Error('device rejected this URL')
    let busy = false
    const result = await dispatchSequentially(urls, async (url) => {
      if (busy) throw new Error('gateway lane full')
      busy = true
      await Promise.resolve()
      busy = false
      seen.push(url)
      if (url === urls[127]) throw failure
      return 'cloud'
    }, new AbortController().signal, () => {})
    expect(seen).toEqual(urls)
    expect(result).toEqual({ ok: 599, link: 0, uncertain: 0, failed: [{ item: urls[127], reason: failure }], unsent: [] })
  })

  test('counts an uncertain in-flight delivery separately after cancellation', async () => {
    const controller = new AbortController()
    const urls = ['first', 'second', 'third']
    const progress: number[] = []
    const sent: string[] = []
    const result = await dispatchSequentially(urls, async (url) => {
      sent.push(url)
      await Promise.resolve()
      if (url === 'second') {
        controller.abort()
        return 'uncertain'
      }
      return 'link'
    }, controller.signal, (done) => progress.push(done))
    expect(sent).toEqual(['first', 'second'])
    expect(progress).toEqual([1, 2])
    expect(result).toEqual({ ok: 1, link: 1, uncertain: 1, failed: [], unsent: ['third'] })
  })

  test('retains only definite failures when some device deliveries are unconfirmed', async () => {
    const definite = transportError('not connected', 'unavailable')
    const uncertain = new RpcError({
      code: -32000,
      message: 'delivery could not be confirmed',
      data: { code: 'unavailable', retryable: false, reason: 'dispatchDeliveryUncertain' },
    })
    const lostReply = transportError('request timed out', 'timeout', 'agent.capture.resolve', true)
    const urls = ['sent', 'offline', 'unconfirmed', 'lost reply']
    const result = await dispatchSequentially(urls, async (url) => {
      if (url === 'offline') throw definite
      if (url === 'unconfirmed') throw uncertain
      if (url === 'lost reply') throw lostReply
      return 'cloud'
    }, new AbortController().signal, () => {})
    expect(result).toEqual({ ok: 1, link: 0, uncertain: 2, failed: [{ item: 'offline', reason: definite }], unsent: [] })
  })
})
