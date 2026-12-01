/**
 * 账户头像的纯函数：FluxCloud 头像地址解析、居中裁方形的尺寸计算、导出格式选择。
 * 不依赖 DOM / astro:env，服务端 BFF 与浏览器共用，也便于单测；canvas 管线见 `avatar-image.ts`。
 */

/** 头像边长上限（像素）；源图更小时不放大。 */
export const AVATAR_SIZE = 256;

/** 上传给 FluxCloud 的正文上限（字节，含）。 */
export const AVATAR_UPLOAD_MAX_BYTES = 1024 * 1024;

/** 选图时允许的源文件上限（字节，含）；超过直接提示，不尝试解码。 */
export const AVATAR_SOURCE_MAX_BYTES = 10 * 1024 * 1024;

/** FluxCloud 接受的上传 Content-Type。 */
export const AVATAR_UPLOAD_TYPES = ["image/png", "image/jpeg", "image/webp"] as const;

/** JPEG 导出质量。 */
export const AVATAR_JPEG_QUALITY = 0.9;

/**
 * FluxCloud 返回的 `avatarUrl`（相对路径 `/api/v1/avatars/...`）→ 可直接放进 `<img src>` 的绝对地址。
 * `base` 是 FluxCloud 根地址（末尾斜杠忽略）；已是 http(s) 绝对地址原样返回；
 * 空值、非 http(s) 方案、协议相对地址（`//host`）、无法解析的相对路径（`base` 为空）一律 null。
 */
export function resolveAvatarUrl(base: string, raw: unknown): string | null {
  if (typeof raw !== "string") return null;
  const url = raw.trim();
  if (url === "") return null;
  if (/^https?:\/\//i.test(url)) return url;
  if (url.startsWith("//") || /^[a-z][a-z0-9+.-]*:/i.test(url)) return null;
  const root = base.replace(/\/+$/, "");
  if (root === "") return null;
  return `${root}${url.startsWith("/") ? "" : "/"}${url}`;
}

export interface AvatarCrop {
  /** 源图裁切起点。 */
  sx: number;
  sy: number;
  /** 源图裁切正方形边长。 */
  side: number;
  /** 输出边长：`min(side, AVATAR_SIZE)`，不放大。 */
  size: number;
}

/**
 * 用户裁剪区域,坐标系 = 摆正后的源图(宽 W、高 H、短边 S):
 * `x = 左边 / W`,`y = 上边 / H`,`size = 边长 / S`。`x`、`y` ∈ [0,1),`size` ∈ (0,1]。
 */
export interface AvatarCropRegion {
  x: number;
  y: number;
  size: number;
}

function isAvatarCropRegion(r: AvatarCropRegion): boolean {
  return Number.isFinite(r.x) && Number.isFinite(r.y) && Number.isFinite(r.size)
    && r.x >= 0 && r.x < 1 && r.y >= 0 && r.y < 1 && r.size > 0 && r.size <= 1;
}

function clamp(value: number, min: number, max: number): number {
  return Math.min(Math.max(value, min), max);
}

/**
 * 算出源图裁切正方形与输出边长;不传 `region` 居中裁最大正方形。
 * 宽或高不是正数、`region` 越界返回 null;裁剪框舍入后夹回图内。
 */
export function avatarCrop(width: number, height: number, region?: AvatarCropRegion): AvatarCrop | null {
  if (!(width > 0) || !(height > 0)) return null;
  const short = Math.floor(Math.min(width, height));
  if (short < 1) return null;
  let side = short;
  let sx = Math.floor((width - side) / 2);
  let sy = Math.floor((height - side) / 2);
  if (region) {
    if (!isAvatarCropRegion(region)) return null;
    side = clamp(Math.round(region.size * short), 1, short);
    sx = clamp(Math.floor(region.x * width), 0, Math.floor(width) - side);
    sy = clamp(Math.floor(region.y * height), 0, Math.floor(height) - side);
  }
  return { sx, sy, side, size: Math.min(side, AVATAR_SIZE) };
}

/** 裁剪对话框的缩放范围。 */
export const CROP_MIN_ZOOM = 1;
export const CROP_MAX_ZOOM = 4;

/** 裁剪视图:缩放 `zoom`(1 = 短边恰好填满视口)与图片左上角相对视口的偏移 `(ox, oy)`(≤ 0)。 */
export interface CropView {
  zoom: number;
  ox: number;
  oy: number;
}

/** 显示比例 `s = V / S × z`(源图像素 → 视口像素)。 */
export function cropScale(viewport: number, width: number, height: number, zoom: number): number {
  return (viewport / Math.min(width, height)) * zoom;
}

/** 缩放夹进 [1, 4];非有限数当 1。 */
export function clampCropZoom(zoom: number): number {
  return Number.isFinite(zoom) ? clamp(zoom, CROP_MIN_ZOOM, CROP_MAX_ZOOM) : CROP_MIN_ZOOM;
}

/** 夹回缩放与偏移,保证图片覆盖整个视口。 */
export function clampCropView(view: CropView, viewport: number, width: number, height: number): CropView {
  const zoom = clampCropZoom(view.zoom);
  const s = cropScale(viewport, width, height, zoom);
  const ox = clamp(Number.isFinite(view.ox) ? view.ox : 0, Math.min(0, viewport - width * s), 0);
  const oy = clamp(Number.isFinite(view.oy) ? view.oy : 0, Math.min(0, viewport - height * s), 0);
  return { zoom, ox, oy };
}

/** 初始视图:1× cover,居中。 */
export function initialCropView(viewport: number, width: number, height: number): CropView {
  const s = cropScale(viewport, width, height, CROP_MIN_ZOOM);
  return clampCropView({ zoom: CROP_MIN_ZOOM, ox: (viewport - width * s) / 2, oy: (viewport - height * s) / 2 }, viewport, width, height);
}

/** 平移 `(dx, dy)` 视口像素并夹回。 */
export function panCropView(view: CropView, dx: number, dy: number, viewport: number, width: number, height: number): CropView {
  return clampCropView({ ...view, ox: view.ox + dx, oy: view.oy + dy }, viewport, width, height);
}

/** 改缩放并让视口内 `focus` 下的图像点保持不动(默认视口中心),再夹回。 */
export function zoomCropView(
  view: CropView,
  zoom: number,
  viewport: number,
  width: number,
  height: number,
  focus: { x: number; y: number } = { x: viewport / 2, y: viewport / 2 },
): CropView {
  const next = clampCropZoom(zoom);
  const ratio = next / view.zoom;
  return clampCropView(
    { zoom: next, ox: focus.x - (focus.x - view.ox) * ratio, oy: focus.y - (focus.y - view.oy) * ratio },
    viewport,
    width,
    height,
  );
}

/** 视口边长变化时按比例换算偏移(`s ∝ V`,画面内容不动)。 */
export function resizeCropView(view: CropView, from: number, to: number, width: number, height: number): CropView {
  const k = to / from;
  return clampCropView({ zoom: view.zoom, ox: view.ox * k, oy: view.oy * k }, to, width, height);
}

/** 当前视图 → 上传用裁剪区域:`x = −ox/s/W`,`y = −oy/s/H`,`size = 1/z`。 */
export function cropRegion(view: CropView, viewport: number, width: number, height: number): AvatarCropRegion {
  const s = cropScale(viewport, width, height, view.zoom);
  return {
    x: clamp(-view.ox / s / width, 0, 1 - Number.EPSILON),
    y: clamp(-view.oy / s / height, 0, 1 - Number.EPSILON),
    size: clamp(1 / view.zoom, Number.EPSILON, 1),
  };
}

/** RGBA 像素里是否有不完全不透明的像素（alpha < 255）。 */
export function hasTransparentPixels(rgba: Uint8ClampedArray): boolean {
  for (let i = 3; i < rgba.length; i += 4) if ((rgba[i] ?? 255) < 255) return true;
  return false;
}

export interface AvatarFormat {
  mime: "image/png" | "image/jpeg";
  /** `canvas.toBlob` 的质量参数；PNG 无损，不传。 */
  quality: number | undefined;
}

/** 有透明像素导出 PNG，否则 JPEG（0.9）。 */
export function avatarFormat(transparent: boolean): AvatarFormat {
  return transparent
    ? { mime: "image/png", quality: undefined }
    : { mime: "image/jpeg", quality: AVATAR_JPEG_QUALITY };
}
