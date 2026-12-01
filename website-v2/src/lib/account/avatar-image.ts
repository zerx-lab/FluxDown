/**
 * 浏览器侧头像处理：解码所选图片 → 按用户裁剪区域（缺省居中最大正方形）裁方形 → 缩到 ≤256 → 有透明像素导出 PNG，否则 JPEG(0.9)。
 * 解码显式按 EXIF 方向摆正，裁剪区域坐标系即摆正后的源图。尺寸计算与格式选择是 `avatar.ts` 里的纯函数。
 */
import {
  AVATAR_SOURCE_MAX_BYTES, AVATAR_UPLOAD_MAX_BYTES, avatarCrop, avatarFormat, hasTransparentPixels, type AvatarCropRegion,
} from "./avatar";

/** 所选文件不能作为头像（过大、无法解码、导出后仍超限）。 */
export class AvatarImageError extends Error {}

function toBlob(canvas: HTMLCanvasElement, mime: string, quality: number | undefined): Promise<Blob | null> {
  const { promise, resolve } = Promise.withResolvers<Blob | null>();
  canvas.toBlob(resolve, mime, quality);
  return promise;
}

export async function prepareAvatar(file: File, region?: AvatarCropRegion): Promise<Blob> {
  if (file.size === 0 || file.size > AVATAR_SOURCE_MAX_BYTES) throw new AvatarImageError("source size");

  let bitmap: ImageBitmap;
  try {
    bitmap = await createImageBitmap(file, { imageOrientation: "from-image" });
  } catch {
    throw new AvatarImageError("decode");
  }
  try {
    const crop = avatarCrop(bitmap.width, bitmap.height, region);
    if (!crop) throw new AvatarImageError("empty image or crop");
    const canvas = document.createElement("canvas");
    canvas.width = crop.size;
    canvas.height = crop.size;
    const ctx = canvas.getContext("2d", { willReadFrequently: true });
    if (!ctx) throw new AvatarImageError("canvas");
    ctx.imageSmoothingQuality = "high";
    ctx.drawImage(bitmap, crop.sx, crop.sy, crop.side, crop.side, 0, 0, crop.size, crop.size);

    const format = avatarFormat(hasTransparentPixels(ctx.getImageData(0, 0, crop.size, crop.size).data));
    const blob = await toBlob(canvas, format.mime, format.quality);
    if (!blob || blob.type !== format.mime || blob.size === 0 || blob.size > AVATAR_UPLOAD_MAX_BYTES) {
      throw new AvatarImageError("export");
    }
    return blob;
  } finally {
    bitmap.close();
  }
}
