import { describe, expect, test } from 'bun:test'
import type { CommunityAccelerationDto, CommunityAccountDto } from '../../../../lib/rpc/protocol'
import { accelerationLine, durationLine, sharingStatus, limitChoices, resetWait } from './community'

// 与 crates/account/src/community.rs 的测试同一组用例。
const account = (acceleration: Partial<CommunityAccelerationDto> | null, reason?: string): CommunityAccountDto => ({
  updatedAtUnixMs: 0,
  blocked: reason === undefined ? null : { reason },
  acceleration: acceleration === null ? null : { available: false, ...acceleration },
  month: { resetsAt: '', uploadedBytes: 0, downloadedBytes: 0, timesHelped: 0, previousUploadedBytes: 0 },
})

describe('community card', () => {
  test('acceleration line', () => {
    const cases = [
      [account({ available: true, basis: 'member' }, 'banned'), 'off', { key: 'communityBlockedBanned' }],
      [account(null, 'later'), 'off', { key: 'communityBlockedOther' }],
      [account(null), 'unknown', { key: 'communityAccelUnknown' }],
      [account({ available: true, basis: 'member', enforceAt: 9 }), 'on', { key: 'communityAccelMember' }],
      [account({ available: true, basis: 'sharing', enforceAt: 9 }), 'on', { key: 'communityAccelSharing' }],
      [account({ available: true, basis: 'shared', remainingMinutes: 90, enforceAt: 9 }), 'on', { key: 'communityAccelOpenUntil', at: 9 }],
      [account({ available: true, basis: 'shared', remainingMinutes: 90 }), 'on', { key: 'communityAccelShared', minutes: 90 }],
      [account({ available: true }), 'on', { key: 'communityAccelOpen' }],
      [account({ available: true, basis: 'sharing', deviceLimit: 3 }), 'unknown', { key: 'communityAccelDevicesFull', count: 3 }],
      [account({}), 'off', { key: 'communityAccelOff' }],
      [account({ exchangePercent: 0 }), 'off', { key: 'communityAccelOffWhileSharing' }],
      [account({ exchangePercent: 150 }), 'off', { key: 'communityAccelOffRate', minutes: 90 }],
    ] as const
    for (const [input, status, line] of cases) expect(accelerationLine(input)).toEqual({ status, line })
  })

  test('sharing status', () => {
    const state = (acceleration: Partial<CommunityAccelerationDto> | null, sharing = true, reason?: string) =>
      sharingStatus({ signedIn: true, sharing, account: account(acceleration, reason) })
    expect(state({ countedAsSharing: true })).toEqual({ active: true, key: 'communityStatusSharing' })
    expect(state({ notCountedReason: 'paused' })).toEqual({ active: false, key: 'communityStatusPaused' })
    expect(state({ notCountedReason: 'unproven' })).toEqual({ active: false, key: 'communityStatusPreparing' })
    expect(state({})).toEqual({ active: false, key: 'communityStatusPreparing' })
    expect(state({ countedAsSharing: true }, false)).toBeNull()
    expect(state({ countedAsSharing: true }, true, 'banned')).toBeNull()
    expect(state(null)).toBeNull()
  })

  test('the month is read again until it moves on', () => {
    expect(resetWait(5000, 2000, 3)).toEqual({ wait: 4000, tries: 0 })
    expect(resetWait(5000, 5000, 0)).toEqual({ wait: 60_000, tries: 1 })
    expect(resetWait(5000, 9000, 4)).toEqual({ wait: 960_000, tries: 5 })
    expect(resetWait(5000, 9000, 5)).toBeNull()
  })

  test('duration', () => {
    expect([0, 59, 60, 61].map((minutes) => durationLine(minutes).key)).toEqual([
      'communityMinutes',
      'communityMinutes',
      'communityHours',
      'communityHoursMinutes',
    ])
  })

  test('a limit outside the choices stays selectable', () => {
    expect(limitChoices([1, 5, 0], 5)).toEqual([1, 5, 0])
    expect(limitChoices([1, 5, 0], 3)).toEqual([1, 3, 5, 0])
    expect(limitChoices([1, 5, 0], 9)).toEqual([1, 5, 9, 0])
    expect(limitChoices([1, 5], 9)).toEqual([1, 5, 9])
  })
})
