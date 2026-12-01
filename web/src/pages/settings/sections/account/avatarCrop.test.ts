import { describe, expect, test } from 'bun:test'
import type { AvatarCrop } from '../../../../lib/rpc'
import { clampCrop, clampZoom, cropZoom, initialCrop, panCrop, viewTransform, wheelZoom, zoomCrop } from './avatarCrop'

const LANDSCAPE = { width: 400, height: 200 }
const PORTRAIT = { width: 200, height: 500 }
const SQUARE = { width: 300, height: 300 }
const V = 300

/** 契约公式：裁剪框像素 left = −ox / s、side = V / s。 */
function pixels(crop: AvatarCrop, image: { width: number; height: number }) {
  const short = Math.min(image.width, image.height)
  return { left: crop.x * image.width, top: crop.y * image.height, side: crop.size * short }
}

describe('initialCrop', () => {
  test('横图：短边（高）填满视口，水平居中', () => {
    const crop = initialCrop(LANDSCAPE)
    expect(crop).toEqual({ x: 0.25, y: 0, size: 1 })
    const view = viewTransform(crop, LANDSCAPE, V)
    expect(view.scale).toBeCloseTo(1.5)
    expect(view.x).toBeCloseTo(-150)
    expect(view.y).toBeCloseTo(0)
  })

  test('竖图：短边（宽）填满视口，垂直居中', () => {
    const crop = initialCrop(PORTRAIT)
    const box = pixels(crop, PORTRAIT)
    expect(box.left).toBe(0)
    expect(box.top).toBeCloseTo(150)
    expect(box.side).toBe(200)
    expect(crop.y).toBeCloseTo(0.3)
    expect(crop.size).toBe(1)
  })

  test('方图：整图', () => {
    expect(initialCrop(SQUARE)).toEqual({ x: 0, y: 0, size: 1 })
  })
})

describe('panCrop', () => {
  test('图向右拖 → 裁剪框左移；横图拖过边界被夹在 x = 0 / 最大值', () => {
    const start = initialCrop(LANDSCAPE)
    // 1× 时 s = 1.5：图向右拖 60 视口像素 = 左移 40 源图像素 = 0.1 W。
    expect(panCrop(start, LANDSCAPE, V, 60, 0).x).toBeCloseTo(0.15)
    expect(panCrop(start, LANDSCAPE, V, 9999, 0).x).toBe(0)
    expect(panCrop(start, LANDSCAPE, V, -9999, 0).x).toBeCloseTo(0.5)
  })

  test('1× 横图纵向无可动空间；竖图横向无可动空间', () => {
    expect(panCrop(initialCrop(LANDSCAPE), LANDSCAPE, V, 0, 500).y).toBe(0)
    expect(panCrop(initialCrop(PORTRAIT), PORTRAIT, V, 500, 0).x).toBe(0)
    expect(panCrop(initialCrop(PORTRAIT), PORTRAIT, V, 0, -9999).y).toBeCloseTo(0.6)
  })

  test('4× 拖到四个角：裁剪框贴边且不越界', () => {
    const zoomed = zoomCrop(initialCrop(SQUARE), SQUARE, 4)
    const topLeft = panCrop(zoomed, SQUARE, V, 9999, 9999)
    expect(topLeft).toEqual({ x: 0, y: 0, size: 0.25 })
    const bottomRight = panCrop(zoomed, SQUARE, V, -9999, -9999)
    expect(bottomRight.x).toBeCloseTo(0.75)
    expect(bottomRight.y).toBeCloseTo(0.75)
  })
})

describe('zoomCrop', () => {
  test('4× 后 size = 0.25，缩放中心（视口中心）下的内容不动', () => {
    const start = initialCrop(LANDSCAPE)
    const zoomed = zoomCrop(start, LANDSCAPE, 4)
    expect(zoomed.size).toBe(0.25)
    expect(cropZoom(zoomed)).toBe(4)
    const before = pixels(start, LANDSCAPE)
    const after = pixels(zoomed, LANDSCAPE)
    expect(after.left + after.side / 2).toBeCloseTo(before.left + before.side / 2)
    expect(after.top + after.side / 2).toBeCloseTo(before.top + before.side / 2)
  })

  test('带焦点缩放：焦点下的源图像素保持不动', () => {
    const start = panCrop(zoomCrop(initialCrop(SQUARE), SQUARE, 2), SQUARE, V, -40, -20)
    const focus = { x: 0.3, y: 0.7 }
    const zoomed = zoomCrop(start, SQUARE, 3, focus)
    const a = pixels(start, SQUARE)
    const b = pixels(zoomed, SQUARE)
    expect(b.left + focus.x * b.side).toBeCloseTo(a.left + focus.x * a.side)
    expect(b.top + focus.y * b.side).toBeCloseTo(a.top + focus.y * a.side)
  })

  test('缩小时越界的裁剪框被夹回图内', () => {
    const corner = panCrop(zoomCrop(initialCrop(SQUARE), SQUARE, 4), SQUARE, V, -9999, -9999)
    const out = zoomCrop(corner, SQUARE, 1)
    expect(out).toEqual({ x: 0, y: 0, size: 1 })
  })

  test('倍数夹到 1–4×，非有限值回到 1×', () => {
    expect(zoomCrop(initialCrop(SQUARE), SQUARE, 9).size).toBe(0.25)
    expect(zoomCrop(initialCrop(SQUARE), SQUARE, 0.2).size).toBe(1)
    expect(clampZoom(Number.NaN)).toBe(1)
  })
})

describe('viewTransform', () => {
  test('任意缩放与平移下图片都覆盖整个视口', () => {
    for (const image of [LANDSCAPE, PORTRAIT, SQUARE]) {
      for (const zoom of [1, 1.7, 2.5, 4]) {
        for (const [dx, dy] of [[0, 0], [9999, 9999], [-9999, -9999], [37, -91]] as const) {
          const crop = panCrop(zoomCrop(initialCrop(image), image, zoom), image, V, dx, dy)
          const { scale, x, y } = viewTransform(crop, image, V)
          expect(x).toBeLessThanOrEqual(1e-9)
          expect(y).toBeLessThanOrEqual(1e-9)
          expect(x + image.width * scale).toBeGreaterThanOrEqual(V - 1e-9)
          expect(y + image.height * scale).toBeGreaterThanOrEqual(V - 1e-9)
        }
      }
    }
  })

  test('与协议换算一致：裁剪框边长 = V / s，左上角 = −偏移 / s', () => {
    const crop = zoomCrop(initialCrop(PORTRAIT), PORTRAIT, 2.5)
    const { scale, x, y } = viewTransform(crop, PORTRAIT, V)
    const box = pixels(crop, PORTRAIT)
    expect(box.side).toBeCloseTo(V / scale)
    expect(box.left).toBeCloseTo(-x / scale)
    expect(box.top).toBeCloseTo(-y / scale)
  })
})

describe('clampCrop', () => {
  test('结果满足协议范围：x、y ∈ [0, 1)，size ∈ (0, 1]', () => {
    for (const image of [LANDSCAPE, PORTRAIT, SQUARE]) {
      for (const raw of [{ x: -5, y: 9, size: 0 }, { x: 2, y: -1, size: 7 }, { x: 0.99, y: 0.99, size: 0.25 }]) {
        const crop = clampCrop(raw, image)
        expect(crop.x).toBeGreaterThanOrEqual(0)
        expect(crop.x).toBeLessThan(1)
        expect(crop.y).toBeGreaterThanOrEqual(0)
        expect(crop.y).toBeLessThan(1)
        expect(crop.size).toBeGreaterThan(0)
        expect(crop.size).toBeLessThanOrEqual(1)
        const box = pixels(crop, image)
        expect(box.left + box.side).toBeLessThanOrEqual(image.width + 1e-9)
        expect(box.top + box.side).toBeLessThanOrEqual(image.height + 1e-9)
      }
    }
  })
})

describe('wheelZoom', () => {
  test('向上滚放大、向下滚缩小，且夹在 1–4×', () => {
    expect(wheelZoom(2, -100)).toBeGreaterThan(2)
    expect(wheelZoom(2, 100)).toBeLessThan(2)
    expect(wheelZoom(1, 500)).toBe(1)
    expect(wheelZoom(4, -500)).toBe(4)
  })
})
