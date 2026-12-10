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
): RemoteTarget[] {
  return mergeDevices(cloudDevices, linkedDevices, presence).map((entry) => ({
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
  if (capture.suggestedTarget === undefined && capture.routingError === undefined) return true
  if (capture.routingError === 'captureRoutingContextRequired' ||
    (!explicitChoice && capture.routingError) || capture.hasCookies || capture.referrer.trim() ||
    capture.headerNames.length > 0) return false
  return explicitChoice || !capture.suggestedTarget ||
    resolveTargetValue(capture.suggestedTarget, targets)?.value === target.value
}

/** Different rule destinations use successive openings of the existing dialog.
 * Do not put an automatic route onto an unrelated manual draft. */
export function captureGroup(
  fresh: readonly PendingCaptureDto[],
  current: readonly PendingCaptureDto[],
  emptyDraft: boolean,
): PendingCaptureDto[] {
  const anchor = current[0] ?? (emptyDraft ? fresh[0] : undefined)
  return fresh.filter((capture) => anchor
    ? capture.suggestedTarget === anchor.suggestedTarget && capture.routingError === anchor.routingError
    : capture.suggestedTarget === undefined && capture.routingError === undefined)
}

/** Keep pending captures for dismissal and stale bindings only while their URL is still in the draft.
 * `entries` is absent when an oversized range makes the parsed draft unavailable. */
export function reconcileCaptureBindings(
  captures: PendingCaptureDto[],
  pending: readonly PendingCaptureDto[],
  entries: readonly { url: string }[] | undefined,
  emptyDraft: boolean,
  shown: Pick<ReadonlySet<string>, 'has'>,
) {
  const shouldRelease = (capture: PendingCaptureDto) =>
    entries !== undefined && !entries.some((entry) => entry.url === capture.url) &&
    !pending.some((item) => item.transactionId === capture.transactionId)
  const bound = captures.some(shouldRelease) ? captures.filter((capture) => !shouldRelease(capture)) : captures
  const urls = new Set(bound.map((item) => item.url))
  const fresh = captureGroup(
    pending.filter((capture) => !shown.has(capture.transactionId) && !urls.has(capture.url)),
    bound,
    emptyDraft,
  ).filter((capture) => {
    if (urls.has(capture.url)) return false
    urls.add(capture.url)
    return true
  })
  return { bound, fresh }
}

/** A capture suggestion survives until the last matching link leaves the draft. */
export function inferCaptureTarget(
  chosenTarget: string | undefined,
  captures: readonly PendingCaptureDto[],
  entries: readonly { url: string }[],
): string | undefined {
  if (chosenTarget !== undefined) return undefined
  return captures.find((capture) => capture.suggestedTarget && entries.some((entry) => entry.url === capture.url))?.suggestedTarget
}

/** A rule can report a missing device without supplying the original device ID. */
export function needsCaptureTargetOverride(
  chosenTarget: string | undefined,
  captures: readonly PendingCaptureDto[],
  entries: readonly { url: string }[],
): boolean {
  return chosenTarget === undefined && captures.some((capture) =>
    capture.routingError === 'captureRoutingTargetUnavailable' &&
    entries.some((entry) => entry.url === capture.url))
}

/** Keep a selected device distinct from local even if its roster entry disappears. */
export function resolveDownloadTarget(value: string, targets: readonly RemoteTarget[]) {
  const remoteSelected = value !== LOCAL_TARGET
  const target = remoteSelected ? resolveTargetValue(value, targets) : null
  return { target, remoteSelected, targetUnavailable: remoteSelected && !target }
}

/** Confirming a merged row must not replace the current paired alias with its cloud ID. */
export function remoteTargetOptionValue(item: RemoteTarget, current: { target: RemoteTarget | null; targetValue: string }): string {
  return item === current.target ? current.targetValue : item.value
}

export function resolveDraftDownloadTarget(
  chosenTarget: string | undefined,
  captures: readonly PendingCaptureDto[],
  entries: readonly { url: string }[],
  targets: readonly RemoteTarget[],
) {
  const inferredTarget = inferCaptureTarget(chosenTarget, captures, entries)
  const targetValue = chosenTarget ?? inferredTarget ?? LOCAL_TARGET
  const resolved = resolveDownloadTarget(targetValue, targets)
  const needsTargetOverride = needsCaptureTargetOverride(chosenTarget, captures, entries)
  // Display the suggestion as a placeholder, not a selected option: Radix only
  // reports changed selections, including when the user confirms the suggestion.
  const pickerValue = needsTargetOverride || inferredTarget !== undefined ? '' : targetValue
  const routingTargetWarning = needsTargetOverride || resolved.targetUnavailable
    ? 'captureRoutingTargetUnavailable'
    : inferredTarget !== undefined && entries.some((entry) => !captures.some((capture) => capture.url === entry.url))
      ? 'captureRoutingConfirmTarget'
      : undefined
  return { ...resolved, inferredTarget, targetValue, needsTargetOverride, pickerValue, routingTargetWarning }
}

/** A pending snapshot is not the source of the draft's URL-to-transaction bindings. */
export function findUnavailableCapture(
  captures: readonly PendingCaptureDto[],
  pending: readonly PendingCaptureDto[],
  entries: readonly { url: string }[],
): PendingCaptureDto | undefined {
  return captures.find((capture) =>
    !pending.some((item) => item.transactionId === capture.transactionId) &&
    entries.some((entry) => entry.url === capture.url))
}

/** A routed batch uses the exact selected transport for both captured and manual rows. */
export function dispatchRoute(
  target: RemoteTarget,
  selectedValue = target.value,
  hasRoutedCapture = false,
): { via: 'link'; fingerprint: string } | { via: 'cloud' } {
  if (selectedValue.startsWith('link:')) {
    return { via: 'link', fingerprint: selectedValue.slice('link:'.length) }
  }
  if (!hasRoutedCapture && target.linkFingerprint !== null && (target.kind === 'link' || target.linkOnline === true)) {
    return { via: 'link', fingerprint: target.linkFingerprint }
  }
  return { via: 'cloud' }
}

/** A cached offer alone is not evidence: the Agent hides claims while dispatch is in flight. */
export function confirmedCaptureReoffers(
  waiting: ReadonlySet<string>,
  projected: readonly PendingCaptureDto[],
  current: readonly PendingCaptureDto[],
): string[] {
  const ids = new Set(current.map((capture) => capture.transactionId))
  return projected
    .map((capture) => capture.transactionId)
    .filter((id) => waiting.has(id) && ids.has(id))
}

/** A category prefill is not an explicit capture directory. */
export function captureSaveDir(capture: PendingCaptureDto, followCategory: boolean): string | undefined {
  if ((!followCategory && capture.saveDirIsCategory) || !capture.saveDir.trim()) return undefined
  return capture.saveDir
}

export function localCaptureSaveDir(
  capture: PendingCaptureDto,
  fallback: string,
  override: string | undefined,
  followCategory = true,
): string {
  return override ?? captureSaveDir(capture, followCategory) ?? fallback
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

export function isDispatchDeliveryUncertain(error: unknown): boolean {
  return error instanceof RpcError && (error.replyLost || error.reason === 'dispatchDeliveryUncertain')
}

/** Each dispatch uses the same serial gateway lane. Await its reply before sending the next. */
export async function dispatchSequentially<T>(
  items: readonly T[],
  send: (item: T) => Promise<'cloud' | 'link' | 'uncertain'>,
  signal: AbortSignal,
  onProgress: (done: number, failed: number) => void,
) {
  const failed: { item: T; reason: unknown }[] = []
  let done = 0
  let uncertain = 0
  let link = 0
  for (const item of items) {
    if (signal.aborted) break
    try {
      const delivery = await send(item)
      if (delivery === 'uncertain') uncertain += 1
      else if (delivery === 'link') link += 1
    } catch (reason) {
      if (isDispatchDeliveryUncertain(reason)) uncertain += 1
      else failed.push({ item, reason })
    }
    onProgress(++done, failed.length)
  }
  return { ok: done - failed.length - uncertain, link, uncertain, failed, unsent: items.slice(done) }
}
