import { describe, expect, test } from 'bun:test'
import { AVATAR_SOURCE_MAX_BYTES, RpcError } from '../../../../lib/rpc'
import type { ApplicationErrorCode, ErrorReason } from '../../../../lib/rpc'
import { avatarErrorKey, avatarSizeAcceptable, bytesToBase64 } from './avatarUpload'

const err = (code: ApplicationErrorCode, extra: { reason?: ErrorReason; field?: string } = {}, rpcCode = -32000) =>
  new RpcError({ code: rpcCode, message: 'x', data: { code, retryable: false, ...extra } })

describe('bytesToBase64', () => {
  test('与 Buffer 编码一致（含填充）', () => {
    for (const bytes of [[], [0], [255, 254], [1, 2, 3], [250, 251, 252, 253]]) {
      const array = Uint8Array.from(bytes)
      expect(bytesToBase64(array)).toBe(Buffer.from(array).toString('base64'))
    }
  })

  test('超过单批长度的大数组不溢出且逐字节一致', () => {
    const array = new Uint8Array(0x8000 * 5 + 3)
    for (let i = 0; i < array.length; i++) array[i] = (i * 31 + 7) & 0xff
    expect(bytesToBase64(array)).toBe(Buffer.from(array).toString('base64'))
  })

  test('只编码视图范围而不是整个底层缓冲', () => {
    const buffer = Uint8Array.from([9, 9, 1, 2, 3, 9]).buffer
    expect(bytesToBase64(new Uint8Array(buffer, 2, 3))).toBe(Buffer.from([1, 2, 3]).toString('base64'))
  })
})

describe('avatarSizeAcceptable', () => {
  test('边界：空文件与超 10 MiB 拒绝，恰为上限放行', () => {
    expect(AVATAR_SOURCE_MAX_BYTES).toBe(10485760)
    expect(avatarSizeAcceptable(0)).toBe(false)
    expect(avatarSizeAcceptable(1)).toBe(true)
    expect(avatarSizeAcceptable(AVATAR_SOURCE_MAX_BYTES)).toBe(true)
    expect(avatarSizeAcceptable(AVATAR_SOURCE_MAX_BYTES + 1)).toBe(false)
  })
})

describe('avatarErrorKey', () => {
  test('data 参数非法 → 图片无效', () => {
    expect(avatarErrorKey(err('invalidArgument', { field: 'data' }))).toBe('accountAvatarInvalid')
    expect(avatarErrorKey(err('invalidArgument', { field: 'data' }, -32602))).toBe('accountAvatarInvalid')
    expect(avatarErrorKey(err('invalidArgument'))).toBe('accountAvatarInvalid')
  })

  test('带 reason 的参数类错误不算图片无效；其他字段同理', () => {
    expect(avatarErrorKey(err('invalidArgument', { reason: 'rateLimited' }))).toBe('accountAvatarFailed')
    expect(avatarErrorKey(err('invalidArgument', { field: 'nickname' }))).toBe('accountAvatarFailed')
  })

  test('对象存储未开 → 不可用', () => {
    expect(avatarErrorKey(err('unavailable', { reason: 'storageUnavailable' }))).toBe('accountAvatarUnavailable')
    expect(avatarErrorKey(err('internal', { reason: 'storageUnavailable' }))).toBe('accountAvatarUnavailable')
  })

  test('其余与非 RpcError → 通用失败', () => {
    expect(avatarErrorKey(err('internal'))).toBe('accountAvatarFailed')
    expect(avatarErrorKey(err('unavailable', { reason: 'cloudUnreachable' }))).toBe('accountAvatarFailed')
    expect(avatarErrorKey(new Error('boom'))).toBe('accountAvatarFailed')
  })
})
