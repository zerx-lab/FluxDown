import { describe, expect, test } from 'bun:test'
import type { AgentSessionDto } from '../lib/rpc'
import { accountAvatarOf, avatarImageUrl } from './accountAvatarState'

const session = (user: Partial<AgentSessionDto['user']>): AgentSessionDto =>
  ({
    user: { id: 'u1', email: 'zed@example.com', nickname: '', membershipOrdinal: null, ...user },
    entitlements: {},
    currentPlan: null,
    device: {},
  }) as unknown as AgentSessionDto

describe('avatarImageUrl', () => {
  test('只放行 http(s)，其余（含缺省 / 空白）回退首字母', () => {
    expect(avatarImageUrl('https://cloud.fluxdown.com/api/v1/avatars/u/0123456789abcdef.png')).toBe('https://cloud.fluxdown.com/api/v1/avatars/u/0123456789abcdef.png')
    expect(avatarImageUrl('  http://127.0.0.1:8080/a.png ')).toBe('http://127.0.0.1:8080/a.png')
    for (const bad of [null, undefined, '', '   ', '/api/v1/avatars/u/a.png', 'javascript:alert(1)', 'data:image/png;base64,AAAA', 'file:///a.png']) {
      expect(avatarImageUrl(bad)).toBeNull()
    }
  })
})

describe('accountAvatarOf', () => {
  test('未登录无头像数据', () => {
    expect(accountAvatarOf(null)).toEqual({ label: null, initial: null, badgeColor: null, imageUrl: null, name: null })
  })

  test('有头像地址时带图，昵称为空回退邮箱前缀并保留首字母兜底', () => {
    const state = accountAvatarOf(session({ avatarUrl: 'https://c.example/a.png' }))
    expect(state.imageUrl).toBe('https://c.example/a.png')
    expect(state.name).toBe('zed')
    expect(state.initial).toBe('Z')
  })

  test('无头像 / null → imageUrl 为 null', () => {
    expect(accountAvatarOf(session({ nickname: ' Neo ' })).imageUrl).toBeNull()
    expect(accountAvatarOf(session({ avatarUrl: null })).imageUrl).toBeNull()
  })
})
