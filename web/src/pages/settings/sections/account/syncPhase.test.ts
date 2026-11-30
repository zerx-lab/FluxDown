import { describe, expect, test } from 'bun:test'
import { syncPhase } from './syncPhase'

describe('同步状态阶段', () => {
  test('同步状态优先级：halted 高于错误，错误高于连接中', () => {
    const base = { enabled: true, lastError: null, dirtyKeys: [] as string[] }
    expect(syncPhase({ ...base, enabled: false, halted: true })).toBe('off')
    expect(syncPhase({ ...base, halted: true, lastError: 'x' })).toBe('halted')
    expect(syncPhase({ ...base, lastErrorReason: 'onlineDeviceLimit' })).toBe('error')
    expect(syncPhase({ ...base, connected: false })).toBe('connecting')
    expect(syncPhase({ ...base, connected: true, dirtyKeys: ['a'] })).toBe('syncing')
    expect(syncPhase({ ...base, connected: true })).toBe('synced')
    // 旧 agent 不带 connected 字段：不误报连接中
    expect(syncPhase(base)).toBe('synced')
  })
})
