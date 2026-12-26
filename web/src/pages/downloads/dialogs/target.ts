// 新建下载「下载到」目标：本服务器 / 云账号其他设备 / 已配对局域网设备的纯规则（校验、下发参数、汇总）。

import { RpcError, TransportError } from '../../../lib/rpc/error'
import { isAbsolutePath } from '../../../lib/rpc/protocol/agent'
import {
  APPLICATION_ERROR_CODE,
  INVALID_PARAMS_CODE,
  INVALID_REQUEST_CODE,
  METHOD_NOT_FOUND_CODE,
  PARSE_ERROR_CODE,
} from '../../../lib/rpc/protocol/error'
import type {
  CaptureResolveParams,
  CloudDevice,
  LinkDeviceInfo,
  LinkDispatchParams,
  PathStyle,
  PendingCaptureDto,
  RemoteDispatchParams,
} from '../../../lib/rpc/protocol'
import { mergeDevices } from '../model/devices'

export const LOCAL_TARGET = 'local'

/**
 * 下拉里的一个远端目标（合并后的设备条目）。`value`：云条目（含挂接直连）= `cloud:<deviceId>`，
 * 独立直连 = `link:<fingerprint>`。
 */
export interface RemoteTarget {
  value: string
  /** `cloud` = 云条目（可能挂接直连）；`link` = 仅直连。 */
  kind: 'cloud' | 'link'
  /** cloud = deviceId；link = 指纹。 */
  id: string
  name: string
  online: boolean | null
  /** 目标自报的默认下载目录；未上报为 null。 */
  defaultSaveDir: string | null
  /** 目标路径风格；无法判定为 null（此时只能交给 agent 校验）。 */
  pathStyle: PathStyle | null
  /** 挂接 / 独立的直连指纹；无直连为 null。 */
  linkFingerprint: string | null
  linkOnline: boolean | null
}

export function buildRemoteTargets(
  cloudDevices: readonly CloudDevice[],
  linkedDevices: readonly LinkDeviceInfo[],
  presence: { cloud: boolean; local: boolean },
  mergePaired = true,
): RemoteTarget[] {
  return mergeDevices(cloudDevices, linkedDevices, presence, mergePaired).map((entry) => ({
    ...entry,
    value: `${entry.kind}:${entry.id}`,
  }))
}

/** 持久化 / 外部传入的目标值解析：`link:<fp>` 已挂接到云条目时解析为该云条目。 */
export function resolveTargetValue(value: string, targets: readonly RemoteTarget[], exactOnly = false): RemoteTarget | null {
  const exact = targets.find((item) => item.value === value)
  if (exact) return exact
  if (exactOnly || !value.startsWith('link:')) return null
  const fingerprint = value.slice('link:'.length)
  return targets.find((item) => item.kind === 'cloud' && item.linkFingerprint === fingerprint) ?? null
}

/** Explicitly selected and retry destinations must not fall back to a different device or to local. */
export function resolveDownloadDestination(
  value: string,
  targets: readonly RemoteTarget[],
  pinned: boolean,
  requiresTarget: boolean,
) {
  const target = resolveTargetValue(value, targets, pinned)
  return { target, unavailable: (pinned || requiresTarget) && value !== LOCAL_TARGET && target === null }
}

/** A device dispatch carries no browser request context. Resolve the live alias,
 * not merely its prefix, so roster removal cannot silently redirect a capture. */
export function captureAllowsRemote(
  capture: PendingCaptureDto,
  target: RemoteTarget,
  targets: readonly RemoteTarget[],
  explicitChoice = false,
): boolean {
  if (capture.saveDirExplicit || capture.routingError === 'captureRoutingContextRequired' ||
    capture.hasCookies || capture.referrer.trim() || capture.headerNames.length > 0) return false
  if (!isRoutedCapture(capture)) return true
  return explicitChoice || !capture.suggestedTarget ||
    resolveTargetValue(capture.suggestedTarget, targets)?.value === target.value
}

export function isRoutedCapture(capture: PendingCaptureDto): boolean {
  return capture.suggestedTarget !== undefined || capture.routingError !== undefined
}

export type CaptureDeliveryEvidence = NonNullable<RpcError['requestDelivery']>

/** A later never-sent attempt must not erase an earlier lost receipt for the same transaction. */
export function markUnsentCaptures(
  captures: readonly PendingCaptureDto[],
  unsent: readonly { url: string }[],
  delivery: ReadonlyMap<string, CaptureDeliveryEvidence>,
): ReadonlyMap<string, CaptureDeliveryEvidence> {
  let next: Map<string, CaptureDeliveryEvidence> | undefined
  for (const entry of unsent) {
    const capture = captures.find((item) => item.url === entry.url)
    if (capture && !delivery.has(capture.transactionId)) {
      next ??= new Map(delivery)
      next.set(capture.transactionId, 'notSent')
    }
  }
  return next ?? delivery
}

export function captureContextUnavailable(
  capture: PendingCaptureDto,
  pending: readonly PendingCaptureDto[],
  delivery: ReadonlyMap<string, CaptureDeliveryEvidence>,
): boolean {
  return delivery.get(capture.transactionId) === 'notSent' &&
    !pending.some((item) => item.transactionId === capture.transactionId)
}

/** A ready snapshot can establish absence only by transaction ID, not by URL.
 * Keep known-unsent captures attached to the draft, even if a restart lost their context. */
export function reconcileCaptures(
  current: PendingCaptureDto[],
  pending: readonly PendingCaptureDto[],
  delivery?: ReadonlyMap<string, CaptureDeliveryEvidence>,
) {
  const retiredUrls = new Set<string>()
  const remaining: PendingCaptureDto[] = []
  for (const capture of current) {
    const live = pending.find((item) => item.transactionId === capture.transactionId)
    const evidence = delivery?.get(capture.transactionId)
    if (live || evidence === 'notSent') remaining.push(live ?? capture)
    else if (evidence === 'receiptLost' || capture.saveDirExplicit || isRoutedCapture(capture)) retiredUrls.add(capture.url)
  }
  return {
    captures: remaining.length === current.length && remaining.every((item, index) => item === current[index])
      ? current
      : remaining,
    retiredUrls,
  }
}

function captureGroupKey(capture: PendingCaptureDto): string {
  return JSON.stringify([capture.suggestedTarget, capture.routingError, capture.saveDirExplicit ? capture.saveDir.trim() : null])
}

/** A category prefill is per capture; a user-selected folder applies to the entire form. */
export function localCaptureSaveDir(capture: PendingCaptureDto, formDir: string, followCategories: boolean): string {
  return followCategories && !capture.saveDirExplicit ? capture.saveDir.trim() : formDir
}

/** Range overflow suppresses all parsed rows, but is not evidence that their links were removed. */
export function inferredDestinationStillApplies(
  targetValue: string,
  captures: readonly PendingCaptureDto[],
  entries: readonly { url: string }[],
  rangeLimitExceeded: boolean,
): boolean {
  return rangeLimitExceeded || captures.some((capture) =>
    capture.suggestedTarget === targetValue && entries.some((entry) => entry.url === capture.url))
}

/** Different rule destinations use successive openings of the existing dialog.
 * Do not put an automatic route onto an unrelated manual draft. */
export function captureGroup(
  fresh: readonly PendingCaptureDto[],
  current: readonly PendingCaptureDto[],
  emptyDraft: boolean,
  { explicitTarget, urlsAlreadyShown }: { explicitTarget?: string; urlsAlreadyShown?: ReadonlySet<string> } = {},
): PendingCaptureDto[] {
  // A device-specific draft is not a capture confirmation, even before the user types a URL.
  if (fresh.length === 0 || (explicitTarget !== undefined && explicitTarget !== LOCAL_TARGET)) return []
  const candidates = fresh.filter((capture) => !urlsAlreadyShown?.has(capture.url) &&
    (explicitTarget === undefined || !isRoutedCapture(capture)))
  const anchor = current[0] ?? (emptyDraft ? candidates[0] : undefined)
  const urls = new Set(current.map((capture) => capture.url))
  return candidates.filter((capture) => {
    const matches = anchor
      ? captureGroupKey(capture) === captureGroupKey(anchor)
      : !isRoutedCapture(capture) && !capture.saveDirExplicit
    if (!matches || urls.has(capture.url)) return false
    urls.add(capture.url)
    return true
  })
}

/** Each dialog can represent a URL only once. Repeated captures need separate confirmations. */
export function remainingCaptureGroups(captures: readonly PendingCaptureDto[]): number {
  const groups = new Map<string, Map<string, number>>()
  for (const capture of captures) {
    const key = captureGroupKey(capture)
    let urls = groups.get(key)
    if (!urls) groups.set(key, urls = new Map())
    urls.set(capture.url, (urls.get(capture.url) ?? 0) + 1)
  }
  let count = 0
  for (const urls of groups.values()) {
    let max = 0
    for (const copies of urls.values()) max = Math.max(max, copies)
    count += max
  }
  return count
}

/** 下发路由：独立直连或挂接且直连在线 → 直连一次性投递；否则走云。 */
export function dispatchRoute(target: RemoteTarget): { via: 'link'; fingerprint: string } | { via: 'cloud' } {
  if (target.linkFingerprint !== null && (target.kind === 'link' || target.linkOnline === true)) {
    return { via: 'link', fingerprint: target.linkFingerprint }
  }
  return { via: 'cloud' }
}

export type SaveDirCheck = 'ok' | 'notAbsolute'

/** 空 = 使用目标默认目录；风格未知无法本地判定，放行交给 agent；否则必须是目标风格的绝对路径。 */
export function checkRemoteSaveDir(saveDir: string, style: PathStyle | null): SaveDirCheck {
  const dir = saveDir.trim()
  if (dir === '' || style === null || style === 'unknown') return 'ok'
  return isAbsolutePath(style, dir) ? 'ok' : 'notAbsolute'
}

/** 校验失败提示里的路径示例。 */
export function pathExample(style: PathStyle | null): string {
  return style === 'windows' ? 'D:\\Downloads' : '/home/user/Downloads'
}

type DispatchInput = Pick<RemoteDispatchParams, 'url' | 'fileName' | 'nameIsHint'>

export function routedCaptureParams(
  capture: PendingCaptureDto,
  input: DispatchInput,
  saveDir: string,
  selectedTarget?: string,
): CaptureResolveParams {
  return {
    transactionId: capture.transactionId,
    accepted: true,
    routeTarget: selectedTarget ?? capture.suggestedTarget,
    fileNameExplicit: !!input.fileName && !input.nameIsHint,
    request: { url: input.url, fileName: input.nameIsHint ? '' : input.fileName ?? '', saveDir },
  }
}

function optionalFields(input: DispatchInput, saveDir: string) {
  const fields: Pick<RemoteDispatchParams, 'fileName' | 'nameIsHint' | 'saveDir'> = {}
  const name = input.fileName?.trim()
  if (name) {
    fields.fileName = name
    if (input.nameIsHint) fields.nameIsHint = true
  }
  const dir = saveDir.trim()
  if (dir !== '') fields.saveDir = dir
  return fields
}

/** 目录为空则不带 `saveDir`（= 目标默认目录）。 */
export function remoteDispatchParams(toDevice: string, input: DispatchInput, saveDir: string): RemoteDispatchParams {
  return { toDevice, url: input.url, ...optionalFields(input, saveDir) }
}

export function linkDispatchParams(fingerprint: string, input: DispatchInput, saveDir: string): LinkDispatchParams {
  return { fingerprint, url: input.url, ...optionalFields(input, saveDir) }
}

function isDispatchDeliveryUncertain(error: unknown): boolean {
  if (!(error instanceof RpcError)) return true
  if (error instanceof TransportError) return error.requestDelivery === 'receiptLost'
  if (error.code !== APPLICATION_ERROR_CODE) {
    return error.data !== undefined || ![PARSE_ERROR_CODE, INVALID_REQUEST_CODE, METHOD_NOT_FOUND_CODE, INVALID_PARAMS_CODE].includes(error.code)
  }
  if (error.reason === 'dispatchDeliveryUncertain') return true
  if (error.data?.dispatchNotDelivered === true || error.reason === 'targetDeviceOffline') return false
  if (error.reason === 'pairingNotFluxDown' || error.reason === 'rateLimited' || error.reason === 'sessionExpired' ||
    (error.appCode === 'unauthorized' &&
      (error.reason === 'peerNotPaired' || error.reason === 'peerClockSkew'))) return true
  switch (error.appCode) {
    case 'protocolIncompatible':
    case 'unauthorized':
    case 'conflict':
    case 'unsupported':
      return false
    case 'invalidArgument':
    case 'notFound':
      // Only recognized legacy dispatch refusals prove non-delivery.
      return error.reason !== 'saveDirUnavailable' && error.reason !== 'peerNotPaired' &&
        error.reason !== 'peerOutdated' && error.reason !== 'remoteTaskGone' && error.reason !== 'taskDeviceMismatch'
    default:
      return true
  }
}

/** Each dispatch uses the same serial gateway lane. Await its reply before sending the next. */
export async function dispatchSequentially<T>(
  items: readonly T[],
  send: (item: T) => Promise<string | true | undefined>,
  signal: AbortSignal,
  onProgress: (done: number, failed: number) => void,
) {
  const failed: { item: T; reason: unknown }[] = []
  const uncertain: T[] = []
  let done = 0
  let disconnected = false
  for (const item of items) {
    if (signal.aborted) break
    try {
      // Routed confirmations use an explicit acceptance flag; ordinary dispatches return a task ID.
      const receipt = await send(item)
      if (receipt !== true && (typeof receipt !== 'string' || !receipt.trim())) uncertain.push(item)
    } catch (reason) {
      if (reason instanceof TransportError && reason.requestDelivery === 'notSent') {
        disconnected = true
        break
      }
      if (isDispatchDeliveryUncertain(reason)) uncertain.push(item)
      else failed.push({ item, reason })
      disconnected = reason instanceof TransportError &&
        reason.requestDelivery === 'receiptLost' && reason.appCode === 'unavailable'
    }
    onProgress(++done, failed.length)
    if (disconnected) break
  }
  return { ok: done - failed.length - uncertain.length, failed, uncertain, unsent: items.slice(done), disconnected }
}
