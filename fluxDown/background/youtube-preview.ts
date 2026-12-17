import { browser } from "wxt/browser";
import { youtubePreviewFields, youtubePreviewResult, type YoutubePreview, type YoutubePreviewResult } from "@/utils/youtube-quality";

const TTL_MS = 5 * 60_000;

function fresh(expiresAt: number, now: number): boolean {
  return Number.isSafeInteger(expiresAt) && now < expiresAt && expiresAt <= now + TTL_MS;
}

type Session = Pick<typeof browser.storage.session, "get" | "set">;
interface Entry {
  scope: string;
  videoId: string;
  expiresAt: number;
  result: Promise<YoutubePreviewResult>;
}

/** 每个标签页只保留最近一次预览。刷新会换播放器和文档，不能按元素 ID 缓存。 */
export class YoutubePreviewCache {
  private readonly entries = new Map<number, Entry>();

  constructor(private readonly session: Session | undefined, private readonly now = Date.now) {}

  storageKey(tabId: number): string {
    return `youtube-preview:${tabId}`;
  }

  forget(tabId: number): void {
    this.entries.delete(tabId);
  }

  get(tabId: number, scope: string, videoId: string, load: () => Promise<unknown>): Promise<YoutubePreviewResult> {
    const previous = this.entries.get(tabId);
    const now = this.now();
    if (previous?.scope === scope && previous.videoId === videoId &&
        (previous.expiresAt === Infinity || fresh(previous.expiresAt, now))) {
      return previous.result;
    }

    const key = this.storageKey(tabId);
    const current = () => this.entries.get(tabId) === entry;
    const run = async (): Promise<YoutubePreviewResult> => {
      // MV3 后台可能已休眠。只恢复已裁剪的显示字段，命中不续期。
      if (!previous && this.session) {
        const stored = await this.session.get(key).catch(() => undefined);
        const saved = stored?.[key] as { scope: string; expiresAt: number; preview: YoutubePreview } | undefined;
        if (saved?.scope === scope && saved.preview?.videoId === videoId && fresh(saved.expiresAt, this.now())) {
          const preview = youtubePreviewFields(videoId, saved.preview.title, saved.preview.variants);
          if (preview) {
            entry.expiresAt = saved.expiresAt;
            return { ok: true, preview };
          }
        }
      }
      const data = await load();
      if (data == null && scope.startsWith("remote:")) return { ok: false, reason: "remote" };
      const result = youtubePreviewResult(data, videoId);
      if (result.ok && current()) {
        entry.expiresAt = this.now() + TTL_MS;
        // 会话配额不足时仍可复用内存结果；绝不存原始清单或下载地址。
        await this.session?.set({ [key]: { scope, expiresAt: entry.expiresAt, preview: result.preview } }).catch(() => {});
      }
      return result;
    };
    // 先登记再开始 I/O，确保同步重入与异步返回看到的是同一个请求。
    const result = Promise.resolve().then(run).catch((): YoutubePreviewResult => ({
      ok: false, reason: scope.startsWith("remote:") ? "remote" : "failed",
    })).then(reply => {
      // 请求已被另一支预览取代时旧调用方会按当前页丢弃；这里不要再把成功结果误报成「页面已变化」。
      if (current() && !reply.ok) this.forget(tabId);
      return reply;
    });
    const entry: Entry = { scope, videoId, expiresAt: Infinity, result };
    this.entries.set(tabId, entry);
    return result;
  }
}

export const youtubePreviews = new YoutubePreviewCache(browser.storage.session);
