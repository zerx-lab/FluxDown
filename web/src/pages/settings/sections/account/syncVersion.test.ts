import { describe, expect, test } from 'bun:test'
import { translate } from '../../../../i18n'
import { outdatedDevicesText, syncVersionNotices } from './syncVersion'

const t = (key: string, params?: Record<string, string | number>) => translate('en', key, params)

describe('同步版本提示', () => {
  test('设备列表带版本，未上报版本用占位文案', () => {
    expect(outdatedDevicesText(t, [{ name: 'Mac', appVersion: '0.5.0' }, { name: 'Phone' }])).toBe(`Mac (0.5.0), Phone (${t('syncVersionUnknown')})`)
  })

  test('无新版本且无过旧设备时没有提示', () => {
    expect(syncVersionNotices(t, {})).toEqual([])
    expect(syncVersionNotices(t, { outdatedDevices: [] })).toEqual([])
  })

  test('新版本与过旧设备可同时出现，新版本在前', () => {
    const notices = syncVersionNotices(t, { newerAppVersion: '0.9.0', outdatedDevices: [{ name: 'Mac', appVersion: '0.5.0' }] })
    expect(notices.map((notice) => notice.title)).toEqual([t('syncVersionNewerTitle'), t('syncVersionOutdatedTitle')])
    expect(notices[0]?.desc.includes('0.9.0')).toBe(true)
    expect(notices[1]?.desc.includes('Mac (0.5.0)')).toBe(true)
  })
})
