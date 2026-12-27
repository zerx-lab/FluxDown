/** 从专辑封面里取一个代表色:面板、频谱与音响的灯都用它。 */

/** sRGB,各分量 0..1 */
export type Tone = readonly [number, number, number];

/** 没有封面,或封面是黑白的:台灯那种橙 */
export const DEFAULT_TONE: Tone = [1, 0.56, 0.24];

const HUES = 24;
/** 平均每个像素至少有这么鲜艳,才算有颜色 */
const COLOURFUL = 0.03;
const SIZE = 32;

/** 面积乘鲜艳程度最大的色相;饱和度与明度固定,配深色底总看得清。 */
export function pickTone(pixels: ArrayLike<number>): Tone {
  const weights = new Float32Array(HUES);
  for (let i = 0; i + 3 < pixels.length; i += 4) {
    const [r, g, b] = [pixels[i] / 255, pixels[i + 1] / 255, pixels[i + 2] / 255];
    const max = Math.max(r, g, b);
    const chroma = max - Math.min(r, g, b);
    if (chroma === 0) continue;
    const sector = max === r ? (g - b) / chroma + 6 : max === g ? (b - r) / chroma + 2 : (r - g) / chroma + 4;
    weights[Math.floor((sector / 6) * HUES) % HUES] += chroma * chroma;
  }
  let best = 0;
  for (let i = 1; i < HUES; i++) if (weights[i] > weights[best]) best = i;
  if (weights[best] < (pixels.length / 4) * COLOURFUL * COLOURFUL) return DEFAULT_TONE;
  const hue = ((best + 0.5) / HUES) * 6;
  // HSL 转 RGB:饱和度 0.92,明度 0.64
  const channel = (offset: number) => 0.64 + 0.92 * 0.36 * (2 * Math.max(0, Math.min(1, Math.abs(((hue + offset) % 6) - 3) - 1)) - 1);
  return [channel(0), channel(4), channel(2)];
}

export async function toneOf(cover: string): Promise<Tone> {
  const image = new Image();
  image.crossOrigin = "anonymous";
  image.src = cover;
  await image.decode();
  const canvas = document.createElement("canvas");
  canvas.width = canvas.height = SIZE;
  const context = canvas.getContext("2d", { willReadFrequently: true });
  if (!context) return DEFAULT_TONE;
  context.drawImage(image, 0, 0, SIZE, SIZE);
  return pickTone(context.getImageData(0, 0, SIZE, SIZE).data);
}
