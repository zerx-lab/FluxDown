// `flux-image:<uuid>` 图片：经宿主取回 data URL，按 id 缓存；失败按 2s 起指数退避重试。
import { type Accessor, type Signal, signal } from "nsh";
import type { ViewNode } from "../protocol";
import type { PortableBridge } from "./bridge";

const MAX_RETRIES = 3;
const RETRY_BASE_MS = 2000;
const MAX_IMAGES = 128;
/** 4 MiB 图片的 base64 长度上限（含前缀余量）。 */
const MAX_DATA_URL = Math.ceil((4 * 1024 * 1024) / 3) * 4 + 32;
const RESOURCE = /^flux-image:([0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12})$/;
const DATA_URL = /^data:image\/(?:png|jpeg|webp);base64,/;

/** `src` 是插件图片资源时返回它的 uuid。 */
export function resourceId(src: string): string | null {
  return RESOURCE.exec(src)?.[1] ?? null;
}

export function isImageDataUrl(src: string): boolean {
  return DATA_URL.test(src);
}

interface Entry {
  url: Signal<string | null>;
  attempts: number;
  timer: ReturnType<typeof setTimeout> | null;
}

export class ImageCache {
  private readonly entries = new Map<string, Entry>();

  constructor(private readonly bridge: PortableBridge) {}

  /** 图片地址；取回前为 `null`。首次访问时开始请求。 */
  url(id: string): Accessor<string | null> {
    let entry = this.entries.get(id);
    if (!entry) {
      entry = { url: signal<string | null>(null), attempts: 0, timer: null };
      if (this.entries.size < MAX_IMAGES) {
        this.entries.set(id, entry);
        this.load(id, entry);
      }
    }
    return entry.url;
  }

  private load(id: string, entry: Entry): void {
    this.bridge.call("portable.image", { id }).then(
      (url) => {
        // 响应形状不对重试也不会变，直接放弃（显示 alt）。
        if (this.entries.get(id) === entry && url.length <= MAX_DATA_URL && isImageDataUrl(url)) entry.url.set(url);
      },
      () => {
        if (this.entries.get(id) !== entry || entry.attempts >= MAX_RETRIES) return;
        const delay = RETRY_BASE_MS * 2 ** entry.attempts;
        entry.attempts += 1;
        entry.timer = setTimeout(() => this.load(id, entry), delay);
      },
    );
  }

  /** 丢掉树里已经没有的图片（连同它们的重试）。 */
  retain(tree: ViewNode): void {
    if (this.entries.size === 0) return;
    const used = new Set<string>();
    const collect = (node: ViewNode) => {
      const src = node.p?.src;
      const id = typeof src === "string" ? resourceId(src) : null;
      if (id) used.add(id);
      node.c?.forEach(collect);
    };
    collect(tree);
    for (const [id, entry] of this.entries) {
      if (used.has(id)) continue;
      if (entry.timer !== null) clearTimeout(entry.timer);
      this.entries.delete(id);
    }
  }

  clear(): void {
    for (const entry of this.entries.values()) if (entry.timer !== null) clearTimeout(entry.timer);
    this.entries.clear();
  }
}
