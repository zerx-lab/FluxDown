// 新建下载「下载到」目标：本服务器 / 云账号其他设备 / 已配对局域网设备的纯规则（校验、下发参数、汇总）。

import { RpcError } from '../../../lib/rpc/error'
import { isAbsolutePath } from '../../../lib/rpc/protocol/agent'
import type {
  CloudDevice,
  LinkDeviceInfo,
  LinkDispatchParams,
  PathStyle,
  PendingCaptureDto,
  RemoteDispatchParams,
} from '../../../lib/rpc'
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
export function resolveTargetValue(value: string, targets: readonly RemoteTarget[]): RemoteTarget | null {
  const exact = targets.find((item) => item.value === value)
  if (exact) return exact
  if (!value.startsWith('link:')) return null
  const fingerprint = value.slice('link:'.length)
  return targets.find((item) => item.kind === 'cloud' && item.linkFingerprint === fingerprint) ?? null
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

/** A pending transaction still owns its URL, even after a lost RPC reply. Only a ready
 * agent snapshot can establish absence, and another capture of the URL is not the same transaction. */
export function reconcileCaptures(current: PendingCaptureDto[], pending: readonly PendingCaptureDto[]) {
  const retiredUrls = new Set<string>()
  const remaining: PendingCaptureDto[] = []
  for (const capture of current) {
    const live = pending.find((item) => item.transactionId === capture.transactionId)
    if (live) remaining.push(live)
    else if (capture.saveDirExplicit || isRoutedCapture(capture)) retiredUrls.add(capture.url)
  }
  return {
    captures: remaining.length === current.length && remaining.every((item, index) => item === current[index])
      ? current
      : remaining,
    retiredUrls,
  }
}

function captureGroupKey(capture: PendingCaptureDto): string {
  return JSON.stringify([capture.suggestedTarget, capture.routingError, capture.saveDir, capture.saveDirExplicit === true])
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

interface DispatchInput {
  url: string
  fileName?: string
}

function optionalFields(input: DispatchInput, saveDir: string): { fileName?: string; saveDir?: string } {
  const fields: { fileName?: string; saveDir?: string } = {}
  const name = input.fileName?.trim()
  if (name) fields.fileName = name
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

/** Only definite rejections can be retried without a capture transaction. */
export function isDispatchRejection(error: unknown): boolean {
  if (!(error instanceof RpcError)) return false
  switch (error.appCode) {
    case 'invalidArgument':
    case 'unauthorized':
    case 'notFound':
    case 'conflict':
    case 'unsupported':
      return true
    default:
      return false
  }
}

/** Each dispatch uses the same serial gateway lane. Await its reply before sending the next. */
export async function dispatchSequentially<T>(
  items: readonly T[],
  send: (item: T) => Promise<void | 'uncertain'>,
  signal: AbortSignal,
  onProgress: (done: number, failed: number) => void,
) {
  const failed: { item: T; reason: unknown }[] = []
  const uncertain: T[] = []
  let done = 0
  for (const item of items) {
    if (signal.aborted) break
    try {
      if (await send(item) === 'uncertain') uncertain.push(item)
    } catch (reason) {
      failed.push({ item, reason })
    }
    onProgress(++done, failed.length)
  }
  return { ok: done - failed.length - uncertain.length, failed, uncertain, unsent: items.slice(done) }
}
