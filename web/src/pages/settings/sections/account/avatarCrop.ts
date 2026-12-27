// 头像裁剪的纯计算（契约见 `agent.profile.setAvatar` 的 `crop`）：
// 裁剪框直接用协议的 `AvatarCrop` 表示（按 EXIF 摆正后的源图归一化坐标），拖动 / 缩放都在源图坐标里夹取，
// 所以任何时刻视口都被图片完整覆盖，且与视口边长无关（窗口缩放不会丢状态）。

import type { AvatarCrop } from '../../../../lib/rpc/protocol'

export const MIN_ZOOM = 1
export const MAX_ZOOM = 4

/** 按 EXIF 摆正后的源图尺寸（像素）。 */
export interface ImageSize {
  width: number
  height: number
}

/** 视口内的归一化焦点（0..1，左上为原点）；缩放时该点下的图像内容保持不动。 */
export interface Focus {
  x: number
  y: number
}

const CENTER: Focus = { x: 0.5, y: 0.5 }

const clamp = (value: number, min: number, max: number): number => Math.min(max, Math.max(min, value))

export function clampZoom(zoom: number): number {
  return Number.isFinite(zoom) ? clamp(zoom, MIN_ZOOM, MAX_ZOOM) : MIN_ZOOM
}

/** 缩放倍数 = 1 / size。 */
export function cropZoom(crop: AvatarCrop): number {
  return 1 / crop.size
}

/** 夹取到合法范围：size ∈ [1/4, 1]，裁剪框完整落在图内。 */
export function clampCrop(crop: AvatarCrop, image: ImageSize): AvatarCrop {
  const short = Math.min(image.width, image.height)
  const size = clamp(crop.size, 1 / MAX_ZOOM, 1 / MIN_ZOOM)
  const side = size * short
  return {
    x: clamp(crop.x, 0, 1 - side / image.width),
    y: clamp(crop.y, 0, 1 - side / image.height),
    size,
  }
}

/** 初始：1×（短边恰好填满视口，cover）并居中。 */
export function initialCrop(image: ImageSize): AvatarCrop {
  const short = Math.min(image.width, image.height)
  return {
    x: (image.width - short) / 2 / image.width,
    y: (image.height - short) / 2 / image.height,
    size: 1,
  }
}

/** 显示比例 s = V / S × z（源图像素 → 视口像素）。 */
export function displayScale(crop: AvatarCrop, image: ImageSize, viewport: number): number {
  return viewport / (crop.size * Math.min(image.width, image.height))
}

/** 图片被拖动 (dx, dy) 视口像素：图向右移，裁剪框就向左移。 */
export function panCrop(crop: AvatarCrop, image: ImageSize, viewport: number, dx: number, dy: number): AvatarCrop {
  const scale = displayScale(crop, image, viewport)
  return clampCrop({ ...crop, x: crop.x - dx / scale / image.width, y: crop.y - dy / scale / image.height }, image)
}

/** 缩放到 `zoom`（夹到 1–4×），保持视口内 `focus` 下的图像内容不动。 */
export function zoomCrop(crop: AvatarCrop, image: ImageSize, zoom: number, focus: Focus = CENTER): AvatarCrop {
  const short = Math.min(image.width, image.height)
  const size = 1 / clampZoom(zoom)
  const fixedX = crop.x * image.width + focus.x * crop.size * short
  const fixedY = crop.y * image.height + focus.y * crop.size * short
  return clampCrop(
    { x: (fixedX - focus.x * size * short) / image.width, y: (fixedY - focus.y * size * short) / image.height, size },
    image,
  )
}

/** 源图以 `transform-origin: 0 0` 按原始尺寸摆放时，视口内应用的 `translate(x, y) scale(scale)`。 */
export function viewTransform(crop: AvatarCrop, image: ImageSize, viewport: number): { scale: number; x: number; y: number } {
  const scale = displayScale(crop, image, viewport)
  return { scale, x: -crop.x * image.width * scale, y: -crop.y * image.height * scale }
}

/** 滚轮缩放：向上滚放大；指数形式使正反滚动可逆。 */
export function wheelZoom(zoom: number, deltaY: number): number {
  return clampZoom(zoom * Math.exp(-deltaY * 0.002))
}
