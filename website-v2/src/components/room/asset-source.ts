/** 浏览器里的素材来源:经 Vite 带内容哈希输出到 `/_astro/`,可长期缓存。 */
import type { AssetSource } from "./engine/assets";

const URLS = import.meta.glob<string>("./assets/*.{glb,webp}", { query: "?url", import: "default", eager: true });

async function get(name: string, signal: AbortSignal, onBytes: (count: number) => void): Promise<Response> {
  const url = URLS[`./assets/${name}`];
  if (!url) throw new Error(`unknown asset: ${name}`);
  const response = await fetch(url, { signal });
  if (!response.ok) throw new Error(`${name}: HTTP ${response.status}`);
  if (!response.body) return response;
  const counter = new TransformStream<Uint8Array<ArrayBuffer>, Uint8Array<ArrayBuffer>>({
    transform(chunk, controller) {
      onBytes(chunk.byteLength);
      controller.enqueue(chunk);
    },
  });
  return new Response(response.body.pipeThrough(counter), { headers: response.headers });
}

/** `onBytes`:每收到一段数据报一次字节数(解压后) */
export const browserAssets = (signal: AbortSignal, onBytes: (count: number) => void): AssetSource => ({
  buffer: async (name) => (await get(name, signal, onBytes)).arrayBuffer(),
  image: async (name, max) => {
    const blob = await (await get(name, signal, onBytes)).blob();
    // 贴图里存的是数据(法线、光照),不能让浏览器做色彩管理或预乘
    const options: ImageBitmapOptions = { colorSpaceConversion: "none", premultiplyAlpha: "none" };
    const bitmap = await createImageBitmap(blob, options);
    const longest = Math.max(bitmap.width, bitmap.height);
    if (!max || longest <= max) return bitmap;
    const small = await createImageBitmap(bitmap, { ...options, resizeWidth: Math.round((bitmap.width * max) / longest), resizeHeight: Math.round((bitmap.height * max) / longest), resizeQuality: "medium" });
    bitmap.close();
    return small;
  },
});
