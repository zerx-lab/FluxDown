import { describe, expect, test } from 'bun:test'
import { RpcError, transportError } from '../../../lib/rpc/error'
import type { CloudDevice, LinkDeviceInfo, PendingCaptureDto } from '../../../lib/rpc'
import { appendLiteralEntries, captureEntry, dispatchInput, editUrlDraft, parseEntries, parseManualInput, parseUrlDraft } from './model'
import {
  buildRemoteTargets,
  captureAllowsRemote,
  captureContextUnavailable,
  captureGroup,
  checkRemoteSaveDir,
  dispatchRoute,
  dispatchSequentially,
  inferredDestinationStillApplies,
  linkDispatchParams,
  LOCAL_TARGET,
  localCaptureSaveDir,
  markUnsentCaptures,
  reconcileCaptures,
  remainingCaptureGroups,
  remoteDispatchParams,
  resolveDownloadDestination,
  resolveTargetValue,
  routedCaptureParams,
} from './target'
import type { CaptureDeliveryEvidence } from './target'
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

for (const nested of ['magnet:?xt=embedded', 'ed2k://|file|embedded|']) {
  test(`a capture containing ${nested} confirms its original URL and exact route`, () => {
    const url = `https://host.test/a.zip?next=${nested}`
    const capture: PendingCaptureDto = {
      transactionId: 'tx', url, fileName: 'report.pdf', suggestedTarget: 'link:fp',
      createdAtUnixMs: 0, fileSize: 0, referrer: '', saveDir: '', hasCookies: false, headerNames: [],
    }
    const draft = appendLiteralEntries({ text: '', literalUrls: new Set() }, [captureEntry(url, capture.fileName)])
    const { entries } = parseManualInput(draft.text, draft.literalUrls)
    expect(inferredDestinationStillApplies('link:fp', [capture], entries, false)).toBe(true)
    expect(routedCaptureParams(capture, entries[0]!, '')).toEqual({
      transactionId: 'tx', accepted: true, routeTarget: 'link:fp', fileNameExplicit: true,
      request: { url, fileName: 'report.pdf', saveDir: '' },
    })
    expect(routedCaptureParams(capture, { url, fileName: 'report.pdf', nameIsHint: true }, '')).toEqual({
      transactionId: 'tx', accepted: true, routeTarget: 'link:fp', fileNameExplicit: false,
      request: { url, fileName: '', saveDir: '' },
    })
    expect(parseEntries(`Link: ${nested}`, false).map((entry) => entry.url)).toEqual([nested])
  })
}

test('routed captures stay bound to their live paired alias and keep browser context local', () => {
  const targets = buildRemoteTargets([cloud({ deviceId: 'dev' })],
    [link({ cloudDeviceId: 'dev' })], { cloud: true, local: true })
  const target = targets[0]!
  const capture: PendingCaptureDto = {
    transactionId: 'capture', url: 'https://host.test/a.zip', fileName: '',
    createdAtUnixMs: 0, fileSize: 0, referrer: '', saveDir: '',
    hasCookies: false, headerNames: [], suggestedTarget: 'link:fp',
  }
  expect(captureAllowsRemote(capture, target, targets)).toBe(true)
  const removed = buildRemoteTargets([cloud({ deviceId: 'dev' })], [], { cloud: true, local: true })
  expect(captureAllowsRemote(capture, removed[0]!, removed)).toBe(false)
  expect(captureAllowsRemote(capture, removed[0]!, removed, true)).toBe(true)
  expect(routedCaptureParams(capture, { url: capture.url }, '', removed[0]!.value).routeTarget).toBe('cloud:dev')
  expect(captureAllowsRemote({ ...capture, hasCookies: true }, target, targets)).toBe(false)
  expect(captureAllowsRemote({ ...capture, headerNames: ['Authorization'] }, target, targets)).toBe(false)
  expect(captureAllowsRemote({ ...capture, routingError: 'captureRoutingContextRequired' }, target, targets)).toBe(false)
  expect(captureAllowsRemote({ ...capture, referrer: 'https://host.test/source' }, target, targets)).toBe(false)
})

test('capture dialogs defer different rule destinations without taking over manual links', () => {
  const base: PendingCaptureDto = {
    transactionId: 'a', url: 'https://host.test/a.zip', fileName: '',
    createdAtUnixMs: 0, fileSize: 0, referrer: '', saveDir: '', hasCookies: false, headerNames: [],
  }
  const a = { ...base, suggestedTarget: 'cloud:a' }
  const b = { ...base, transactionId: 'b', suggestedTarget: 'cloud:b' }
  const plain = { ...base, transactionId: 'plain' }
  expect(captureGroup([a, b, plain], [], true)).toEqual([a])
  expect(captureGroup([b, plain], [a], false)).toEqual([])
  expect(captureGroup([b, plain], [], false)).toEqual([plain])
  expect(captureGroup([b, plain], [], true)).toEqual([b])
  const duplicate = { ...a, transactionId: 'repeated-a' }
  expect(captureGroup([a, duplicate, b, plain], [], true)).toEqual([a])
  expect(remainingCaptureGroups([duplicate, b, plain])).toBe(3)
  expect(remainingCaptureGroups([a, duplicate, { ...a, url: 'https://host.test/b.zip' }])).toBe(2)
})

test('a sidebar device draft leaves captures for a separate confirmation, even before the first URL', () => {
  const capture: PendingCaptureDto = {
    transactionId: 'rule', url: 'https://host.test/a.zip', fileName: '',
    createdAtUnixMs: 0, fileSize: 0, referrer: '', saveDir: '/sender',
    hasCookies: false, headerNames: [], suggestedTarget: 'cloud:rule',
  }
  expect(captureGroup([capture], [], true, { explicitTarget: 'link:sidebar' })).toEqual([])
  expect(captureGroup([capture], [], true, { explicitTarget: 'cloud:rule' })).toEqual([])
  expect(captureGroup([capture], [], true)).toEqual([capture])
})

test('explicit capture folders do not take over a manual draft or mix with category prefills', () => {
  const capture: PendingCaptureDto = {
    transactionId: 'explicit', url: 'https://host.test/a.zip', fileName: '',
    createdAtUnixMs: 0, fileSize: 0, referrer: '', saveDir: '/sender',
    saveDirExplicit: true, hasCookies: false, headerNames: [],
  }
  const category = { ...capture, transactionId: 'category', url: 'https://host.test/b.zip', saveDirExplicit: false }
  expect(captureGroup([capture], [], false)).toEqual([])
  expect(captureGroup([capture, category], [], true)).toEqual([capture])
  const targets = buildRemoteTargets([cloud({ deviceId: 'dev' })], [], { cloud: true, local: true })
  expect(captureAllowsRemote(capture, targets[0]!, targets, true)).toBe(false)
  expect(captureAllowsRemote(category, targets[0]!, targets, true)).toBe(true)
})

test('category prefills group together without sharing a destination, while explicit directories split', () => {
  const video: PendingCaptureDto = {
    transactionId: 'video', url: 'https://host.test/a.mp4', fileName: '',
    createdAtUnixMs: 0, fileSize: 0, referrer: '', saveDir: '/Videos', hasCookies: false, headerNames: [],
  }
  const archive = { ...video, transactionId: 'archive', url: 'https://host.test/b.zip', saveDir: '/Archives', saveDirExplicit: false }
  const uncategorized = { ...video, transactionId: 'other', url: 'https://host.test/c.txt', saveDir: '' }
  const captures = [video, archive, uncategorized]
  expect(captureGroup(captures, [], true)).toEqual(captures)
  expect(captureGroup([archive, uncategorized], [video], false)).toEqual([archive, uncategorized])
  expect(remainingCaptureGroups(captures)).toBe(1)
  expect(captures.map((capture) => localCaptureSaveDir(capture, '/Videos', true))).toEqual([
    '/Videos', '/Archives', '',
  ])
  expect(captures.map((capture) => localCaptureSaveDir(capture, '/Chosen', false))).toEqual([
    '/Chosen', '/Chosen', '/Chosen',
  ])
  const explicitlyFiled = captures.map((capture) => ({ ...capture, saveDirExplicit: true }))
  expect(captureGroup(explicitlyFiled, [], true)).toEqual([explicitlyFiled[0]!])
  expect(remainingCaptureGroups(explicitlyFiled)).toBe(3)
})

test('a lost routed receipt stays bound to a live transaction, not to a later capture of its URL', () => {
  const capture: PendingCaptureDto = {
    transactionId: 'sent', url: 'https://host.test/a.zip', fileName: '',
    createdAtUnixMs: 0, fileSize: 0, referrer: '', saveDir: '',
    hasCookies: false, headerNames: [], suggestedTarget: 'cloud:rule',
  }
  const next = { ...capture, transactionId: 'next' }
  const rejected = { ...capture, routingError: 'captureRoutingDispatchFailed' as const }
  const live = reconcileCaptures([capture], [next, rejected])
  expect(live.captures).toEqual([rejected])
  expect(live.retiredUrls.has(capture.url)).toBe(false)

  const gone = reconcileCaptures(live.captures, [next])
  expect(gone.captures).toEqual([])
  expect(gone.retiredUrls).toEqual(new Set([capture.url]))
  expect(captureGroup([next], gone.captures, true, { urlsAlreadyShown: new Set([capture.url]) })).toEqual([])
  expect(captureGroup([next], [], true)).toEqual([next])
})

test('a restart retires the lost receipt but cannot turn never-sent captures into plain URLs', async () => {
  const first: PendingCaptureDto = {
    transactionId: 'first', url: 'https://host.test/first', fileName: '', suggestedTarget: 'cloud:dev',
    createdAtUnixMs: 0, fileSize: 0, referrer: '', saveDir: '', hasCookies: false, headerNames: [],
  }
  const unsent = { ...first, transactionId: 'unsent', url: 'https://host.test/unsent' }
  const later = { ...first, transactionId: 'later', url: 'https://host.test/later' }
  const captures = [first, unsent, later]
  const summary = await dispatchSequentially(captures, async (capture) => {
    if (capture === first) throw transportError('no receipt', 'timeout', 'receiptLost')
    throw transportError('not connected', 'unavailable', 'notSent')
  }, new AbortController().signal, () => {})
  expect(summary.uncertain).toEqual([first])
  const delivery = markUnsentCaptures(captures, summary.unsent, new Map<string, CaptureDeliveryEvidence>([['first', 'receiptLost']]))
  const afterRestart = reconcileCaptures(captures, [], delivery)
  expect(afterRestart.retiredUrls).toEqual(new Set([first.url]))
  expect(afterRestart.captures).toEqual([unsent, later])
  expect(captureContextUnavailable(unsent, [], delivery)).toBe(true)
  expect(captureContextUnavailable(later, [], delivery)).toBe(true)

  const duplicate = { ...unsent, transactionId: 'new' }
  const afterDuplicate = reconcileCaptures(afterRestart.captures, [duplicate], delivery)
  expect(afterDuplicate.captures).toEqual([unsent, later])
  expect(captureContextUnavailable(unsent, [duplicate], delivery)).toBe(true)
  expect(captureGroup([duplicate], afterDuplicate.captures, false)).toEqual([])
  expect(captureContextUnavailable(unsent, [unsent], delivery)).toBe(false)
})

test('an oversized range does not erase the previously inferred destination', () => {
  const capture: PendingCaptureDto = {
    transactionId: 'rule', url: 'https://host.test/video.mp4', fileName: '', suggestedTarget: 'cloud:dev',
    createdAtUnixMs: 0, fileSize: 0, referrer: '', saveDir: '', hasCookies: false, headerNames: [],
  }
  const draft = parseManualInput(`${capture.url}\nhttps://host.test/video[1-9999].mp4`)
  expect(draft.entries).toEqual([])
  expect(inferredDestinationStillApplies('cloud:dev', [capture], draft.entries, draft.rangeLimitExceeded)).toBe(true)
  const removed = parseManualInput('https://host.test/other.mp4')
  expect(inferredDestinationStillApplies('cloud:dev', [capture], removed.entries, removed.rangeLimitExceeded)).toBe(false)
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
  test('cloud and paired dispatch preserve browser intent across same-URL replacement and explicit rename', () => {
    const url = 'https://example.test/file'
    const fileName = 'browser.zip'
    const original = { transactionId: 'first', url, fileName }
    const replacement = { transactionId: 'second', url, fileName: 'new.pdf' }
    const draft = appendLiteralEntries({ text: '', literalUrls: new Set() }, [captureEntry(url, fileName, original.transactionId)])
    for (const pending of [original, replacement]) {
      const [entry] = parseUrlDraft(draft, [pending]).entries
      for (const rename of ['', pending.fileName]) {
        const input = dispatchInput(entry, rename)
        const expected = { url, fileName: pending.fileName, ...(rename ? {} : { nameIsHint: true }) }
        expect(remoteDispatchParams('device', input, '')).toEqual({ toDevice: 'device', ...expected })
        expect(linkDispatchParams('fp', input, '')).toEqual({ fingerprint: 'fp', ...expected })
      }
    }
  })

  test('cloud and paired dispatch treat aria2c -o as explicit even when it matches a replaced prefill', () => {
    const url = 'https://example.test/file'
    const fileName = 'browser.zip'
    const empty = { text: '', literalUrls: new Set<string>() }
    const generated = appendLiteralEntries(empty, [captureEntry(url, fileName, 'original')])
    const command = `aria2c -o ${fileName} ${url}`
    const edited = editUrlDraft(generated, command, command.length, command)
    const replacement = { transactionId: 'replacement', url, fileName: 'new.pdf' }
    const draft = appendLiteralEntries(edited, [captureEntry(url, replacement.fileName, replacement.transactionId)])
    const [entry] = parseUrlDraft(draft, [replacement]).entries
    const input = dispatchInput(entry, '')
    expect(remoteDispatchParams('device', input, '')).toEqual({ toDevice: 'device', url, fileName })
    expect(linkDispatchParams('fp', input, '')).toEqual({ fingerprint: 'fp', url, fileName })
  })

  for (const fileName of ['', 'report.zip']) test(`same-URL replacement dispatches its hint for an untouched URL with initial name "${fileName}"`, () => {
    const url = 'https://example.test/report.zip'
    const original = captureEntry(url, fileName, 'original')
    const replacement = { transactionId: 'replacement', url, fileName: 'new.pdf' }
    const empty = { text: '', literalUrls: new Set<string>() }
    const generated = appendLiteralEntries(empty, [original])
    expect(generated.text).toBe(url)

    const urlEdited = editUrlDraft(generated, url, url.length, url)
    const withOutput = (out: string) => {
      const suffix = `\n  out=${out}`
      return editUrlDraft(generated, url + suffix, url.length + suffix.length, suffix)
    }
    for (const [draft, expectedName] of [
      [generated, { fileName: 'new.pdf', nameIsHint: true }],
      [urlEdited, {}],
      [withOutput(''), {}],
      [withOutput('manual.pdf'), { fileName: 'manual.pdf' }],
      [{ ...empty, text: url }, {}],
    ] as const) {
      const appended = appendLiteralEntries(draft, [captureEntry(url, replacement.fileName, replacement.transactionId)])
      const [entry] = parseUrlDraft(appended, [replacement]).entries
      const input = dispatchInput(entry, '')
      expect(remoteDispatchParams('device', input, '')).toEqual({ toDevice: 'device', url, ...expectedName })
      expect(linkDispatchParams('fp', input, '')).toEqual({ fingerprint: 'fp', url, ...expectedName })
    }
  })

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

  test('retry keeps the explicit destination unavailable rather than choosing an alias or local', () => {
    const cloudDevices = [cloud({ deviceId: 'dev' })]
    const attached = [link({ cloudDeviceId: 'dev' })]
    const prior = buildRemoteTargets(cloudDevices, attached, presence, false)
    expect(resolveDownloadDestination('link:fp', prior, true, false).target?.value).toBe('link:fp')
    const afterRosterChange = buildRemoteTargets(cloudDevices, attached, presence)
    expect(resolveDownloadDestination('link:fp', afterRosterChange, true, false)).toEqual({ target: null, unavailable: true })
    expect(resolveDownloadDestination('link:fp', [], true, false)).toEqual({ target: null, unavailable: true })
    expect(resolveDownloadDestination(LOCAL_TARGET, afterRosterChange, true, false)).toEqual({ target: null, unavailable: false })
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
    expect(standalone && dispatchRoute(standalone)).toEqual({ via: 'link', fingerprint: 'fp' })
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
    const failure = new RpcError({ code: -32000, message: 'invalid URL', data: { code: 'invalidArgument', retryable: false, dispatchNotDelivered: true } })
    let busy = false
    const result = await dispatchSequentially(urls, async (url) => {
      if (busy) throw new Error('gateway lane full')
      busy = true
      await Promise.resolve()
      busy = false
      seen.push(url)
      if (url === urls[127]) throw failure
      return `task-${url}`
    }, new AbortController().signal, () => {})
    expect(seen).toEqual(urls)
    expect(result).toEqual({ ok: 599, failed: [{ item: urls[127], reason: failure }], uncertain: [], unsent: [], disconnected: false })
  })

  test('stops before the next RPC and reports the result of the in-flight request', async () => {
    const controller = new AbortController()
    const urls = ['first', 'second', 'third']
    const progress: number[] = []
    const sent: string[] = []
    const result = await dispatchSequentially(urls, async (url) => {
      sent.push(url)
      await Promise.resolve()
      if (url === 'second') {
        controller.abort()
        return undefined
      }
      return `task-${url}`
    }, controller.signal, (done) => progress.push(done))
    expect(sent).toEqual(['first', 'second'])
    expect(progress).toEqual([1, 2])
    expect(result).toEqual({ ok: 1, failed: [], uncertain: ['second'], unsent: ['third'], disconnected: false })
  })

  test('retains only proven refusals after a mixed dispatch batch', async () => {
    const unavailable = (reason?: 'dispatchDeliveryUncertain' | 'targetDeviceOffline' | 'rateLimited', dispatchNotDelivered = false) =>
      new RpcError({ code: -32000, message: 'unavailable', data: { code: 'unavailable', retryable: true, reason, dispatchNotDelivered } })
    const responses = [
      ['accepted', 'task-id'],
      ['capture-accepted', true],
      ['malformed', ' '],
      ['timeout', transportError('timed out', 'timeout', 'receiptLost')],
      ['legacy-unavailable', unavailable()],
      ['not-delivered', unavailable(undefined, true)],
      ['legacy-rate-limit', unavailable('rateLimited')],
      ['confirmed-rate-limit', unavailable('rateLimited', true)],
      ['legacy-invalid', new RpcError({ code: -32000, message: 'invalid argument', data: { code: 'invalidArgument', retryable: false } })],
      ['legacy-not-found', new RpcError({ code: -32000, message: 'not found', data: { code: 'notFound', retryable: false } })],
      ['legacy-unauthorized', new RpcError({ code: -32000, message: 'unauthorized', data: { code: 'unauthorized', retryable: false, reason: 'sessionExpired' } })],
      ['uncertain', unavailable('dispatchDeliveryUncertain', true)],
      ['offline', unavailable('targetDeviceOffline')],
      ['broken-error', new RpcError({ code: -32000, message: 'malformed failure' })],
      ['remote-code-collision', new RpcError({ code: -32001, message: 'remote failure' })],
      ['future-reason', new RpcError({ code: -32000, message: 'unknown', data: JSON.parse('{"code":"invalidArgument","reason":"futureReason","retryable":false}') })],
      ['known-refusal', new RpcError({ code: -32000, message: 'directory', data: { code: 'invalidArgument', retryable: false, reason: 'saveDirUnavailable' } })],
      ['invalid-params', new RpcError({ code: -32602, message: 'invalid params' })],
    ] as const
    const sent: string[] = []
    const result = await dispatchSequentially(responses, async ([item, reply]) => {
      sent.push(item)
      if (reply instanceof RpcError) throw reply
      return reply
    }, new AbortController().signal, () => {})
    expect(sent).toEqual(responses.map(([item]) => item))
    expect(result.ok).toBe(2)
    expect(result.uncertain.map(([item]) => item)).toEqual([
      'malformed', 'timeout', 'legacy-unavailable', 'legacy-rate-limit', 'legacy-invalid', 'legacy-not-found',
      'legacy-unauthorized', 'uncertain', 'broken-error', 'remote-code-collision', 'future-reason',
    ])
    expect(result.failed.map(({ item: [item] }) => item)).toEqual(['not-delivered', 'confirmed-rate-limit', 'offline', 'known-refusal', 'invalid-params'])
  })

  test('a lost receipt does not hide URLs that never went out after disconnect', async () => {
    const urls = ['https://host.test/first', 'https://host.test/second', 'https://host.test/third']
    const attempted: string[] = []
    const result = await dispatchSequentially(urls, async (url) => {
      attempted.push(url)
      throw url === urls[0]
        ? transportError('no receipt', 'timeout', 'receiptLost')
        : transportError('not connected', 'unavailable', 'notSent')
    }, new AbortController().signal, () => {})
    expect(attempted).toEqual(urls.slice(0, 2))
    expect(result).toEqual({ ok: 0, failed: [], uncertain: [urls[0]], unsent: urls.slice(1), disconnected: true })
  })

  test('a connection loss with a receipt pending stops before the next dispatch', async () => {
    const urls = ['https://host.test/first', 'https://host.test/second']
    const attempted: string[] = []
    const result = await dispatchSequentially(urls, async (url) => {
      attempted.push(url)
      throw transportError('connection closed', 'unavailable', 'receiptLost')
    }, new AbortController().signal, () => {})
    expect(attempted).toEqual(urls.slice(0, 1))
    expect(result).toEqual({ ok: 0, failed: [], uncertain: [urls[0]], unsent: urls.slice(1), disconnected: true })
  })
})
