// 自定义头像上传的纯逻辑：文件 → base64、体积预检、错误 → 文案键（契约见 `agent.profile.setAvatar`）。

import { RpcError } from '../../../../lib/rpc/error'
import { AVATAR_SOURCE_MAX_BYTES, INVALID_PARAMS_CODE } from '../../../../lib/rpc/protocol'

/** 文件选择器接受的类型（与 agent 可解码的格式一致）。 */
export const AVATAR_ACCEPT = 'image/png,image/jpeg,image/webp,image/gif,image/bmp'

/** `String.fromCharCode.apply` 的单批长度，远低于各引擎的参数个数上限。 */
const BASE64_CHUNK = 0x8000

/** 标准 base64（带填充）；分块转二进制串，避免大数组一次展开导致栈溢出。 */
export function bytesToBase64(bytes: Uint8Array): string {
  let binary = ''
  for (let offset = 0; offset < bytes.length; offset += BASE64_CHUNK) {
    binary += String.fromCharCode.apply(null, bytes.subarray(offset, offset + BASE64_CHUNK) as unknown as number[])
  }
  return btoa(binary)
}

/** 空文件或超过 agent 的源图上限 → 不必发请求，直接提示图片无效。 */
export function avatarSizeAcceptable(size: number): boolean {
  return size > 0 && size <= AVATAR_SOURCE_MAX_BYTES
}

export type AvatarErrorKey = 'accountAvatarInvalid' | 'accountAvatarUnavailable' | 'accountAvatarFailed'

/**
 * 上传失败 → 文案键：参数 `data` 不合法（图片不可解码 / 过大 / base64 非法，无 reason 的 invalidArgument）→ 图片无效；
 * 云端对象存储未开（`storageUnavailable`）→ 暂不可用；其余 → 通用失败（调用方把 `{error}` 填现有错误文案）。
 */
export function avatarErrorKey(error: unknown): AvatarErrorKey {
  if (!(error instanceof RpcError)) return 'accountAvatarFailed'
  if (error.reason === undefined && (error.code === INVALID_PARAMS_CODE || error.appCode === 'invalidArgument') && (error.field === undefined || error.field === 'data')) return 'accountAvatarInvalid'
  if (error.reason === 'storageUnavailable') return 'accountAvatarUnavailable'
  return 'accountAvatarFailed'
}
