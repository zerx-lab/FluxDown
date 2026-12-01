// 裁剪前的本地解码：`<img>` 默认按 EXIF 方向摆正，`naturalWidth/Height` 即摆正后的尺寸（与协议 `AvatarCrop` 的坐标系一致）。

import type { ImageSize } from './avatarCrop'

export interface AvatarPreview extends ImageSize {
  /** 调用方负责 `URL.revokeObjectURL`。 */
  url: string
}

/** 浏览器无法解码（或尺寸为 0）→ 抛错，调用方按「图片无效」提示。 */
export async function loadAvatarPreview(file: Blob): Promise<AvatarPreview> {
  const url = URL.createObjectURL(file)
  try {
    const image = new Image()
    image.src = url
    await image.decode()
    if (image.naturalWidth === 0 || image.naturalHeight === 0) throw new Error('empty image')
    return { url, width: image.naturalWidth, height: image.naturalHeight }
  } catch (error) {
    URL.revokeObjectURL(url)
    throw error
  }
}
