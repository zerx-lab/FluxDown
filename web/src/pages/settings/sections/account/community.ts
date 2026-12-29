// 社区加速卡片的显示规则（与 GPUI `crates/account/src/community.rs` 逐条镜像，两端测试用同一组用例）。

import type { CommunityAccountDto, CommunityStateDto } from '../../../../lib/rpc/protocol'

export const COMMUNITY_PRIVACY_URL = 'https://fluxdown.com/privacy#community'

/** 一行文案：`{time}` 取 `minutes`，`{date}` 取 `at`（Unix 秒），`{n}` 取 `count`。 */
export interface CommunityLine {
  key: string
  minutes?: number
  at?: number
  count?: number
}

export type AccelerationStatus = 'on' | 'off' | 'unknown'

const BLOCKED_KEYS: Readonly<Record<string, string>> = {
  disabled: 'communityBlockedDisabled',
  banned: 'communityBlockedBanned',
  rollout: 'communityBlockedRollout',
  upgrade: 'communityBlockedUpgrade',
}

const NOT_COUNTED_KEYS: Readonly<Record<string, string>> = {
  paused: 'communityStatusPaused',
  offline: 'communityStatusOffline',
  low_upload: 'communityStatusLowUpload',
  suspended: 'communityStatusSuspended',
  no_content: 'communityStatusNoContent',
}

export function accelerationLine(account: CommunityAccountDto): { status: AccelerationStatus; line: CommunityLine } {
  if (account.blocked) {
    return { status: 'off', line: { key: BLOCKED_KEYS[account.blocked.reason] ?? 'communityBlockedOther' } }
  }
  const own = account.acceleration
  if (!own) return { status: 'unknown', line: { key: 'communityAccelUnknown' } }
  if (own.available) {
    if (own.deviceLimit != null) return { status: 'unknown', line: { key: 'communityAccelDevicesFull', count: own.deviceLimit } }
    const at = own.enforceAt ?? undefined
    if (own.basis === 'member') return { status: 'on', line: { key: 'communityAccelMember' } }
    if (own.basis === 'sharing') return { status: 'on', line: { key: 'communityAccelSharing' } }
    // 规则还没有生效：用不到换来的时长，说明从哪天起需要它。
    if (at !== undefined) return { status: 'on', line: { key: 'communityAccelOpenUntil', at } }
    if (own.basis === 'shared') return { status: 'on', line: { key: 'communityAccelShared', minutes: own.remainingMinutes ?? 0 } }
    return { status: 'on', line: { key: 'communityAccelOpen' } }
  }
  const percent = own.exchangePercent ?? null
  if (percent === null) return { status: 'off', line: { key: 'communityAccelOff' } }
  if (percent === 0) return { status: 'off', line: { key: 'communityAccelOffWhileSharing' } }
  return { status: 'off', line: { key: 'communityAccelOffRate', minutes: Math.floor((60 * percent) / 100) } }
}

/** 标题右侧的共享状态；没有开启或还没有数据时不显示。 */
export function sharingStatus(state: CommunityStateDto): { active: boolean; key: string } | null {
  const own = state.account?.acceleration
  if (!state.sharing || !own || state.account?.blocked) return null
  if (own.countedAsSharing) return { active: true, key: 'communityStatusSharing' }
  return { active: false, key: NOT_COUNTED_KEYS[own.notCountedReason ?? ''] ?? 'communityStatusPreparing' }
}

const RESET_RETRY_MS = 60_000
const RESET_TRIES = 5

/** 多久之后重新读取本月数据，以及届时已经试过几次。到了重置时刻数据还没有更新
 *  （读取失败，或本机时钟偏快）时逐次加倍地再试；`null` = 不再试。 */
export function resetWait(resetsAtMs: number, nowMs: number, tries: number): { wait: number; tries: number } | null {
  const ahead = resetsAtMs - nowMs
  // 错开一秒，避免两边时钟相差几毫秒时读到上个月。
  if (ahead > 0) return { wait: ahead + 1000, tries: 0 }
  return tries < RESET_TRIES ? { wait: RESET_RETRY_MS * 2 ** tries, tries: tries + 1 } : null
}

export function durationLine(minutes: number): { key: string; params: { h: number; m: number } } {
  const params = { h: Math.floor(minutes / 60), m: minutes % 60 }
  if (params.h === 0) return { key: 'communityMinutes', params }
  return { key: params.m === 0 ? 'communityHours' : 'communityHoursMinutes', params }
}

const MIB = 2 ** 20
const GIB = 2 ** 30
/** 可选的总上传速度（字节/秒）；`0` = 不限。 */
export const SPEED_CHOICES: readonly number[] = [MIB / 8, MIB / 4, MIB / 2, MIB, 2 * MIB, 5 * MIB, 10 * MIB, 20 * MIB, 50 * MIB, 100 * MIB, 0]
/** 可选的每日上传量（字节）；`0` = 不限。 */
export const DAILY_CHOICES: readonly number[] = [GIB, 2 * GIB, 5 * GIB, 10 * GIB, 20 * GIB, 50 * GIB, 100 * GIB, 200 * GIB, 500 * GIB, 0]

/** 下拉的选项：当前值不在其中时按大小插入，`0`（不限）始终在最后。 */
export function limitChoices(choices: readonly number[], current: number): number[] {
  if (choices.includes(current)) return [...choices]
  const at = choices.findIndex((choice) => choice === 0 || choice > current)
  return choices.toSpliced(at < 0 ? choices.length : at, 0, current)
}
