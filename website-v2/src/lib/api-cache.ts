/**
 * 进程内 API 响应缓存（Astro node standalone 单进程，模块单例跨路由共享）。
 *
 * /api/release 与 /api/changelog 用它缓存 GitHub API 响应以保护配额；
 * /api/webhooks/github 在收到 GitHub `release` 事件时调用 bustApiCaches()
 * 立即失效，保证发版后官网下载地址即时更新（无需等 TTL 过期）。
 *
 * 回源可能耗时数十秒（全量 release 列表数 MB）：回源前取 cacheGeneration()，
 * 写回时交给 setCached 校验；期间发生过失效则丢弃，否则发版前开始的回源会把
 * 旧数据写回缓存并顶着 TTL 一直生效。
 */

interface CacheEntry {
  data: unknown;
  timestamp: number;
}

const store = new Map<string, CacheEntry>();
let generation = 0;

/** 当前缓存代：回源前读取，写回时传给 setCached */
export function cacheGeneration(): number {
  return generation;
}

/** 读取缓存；不存在或超过 ttlMs 时返回 null */
export function getCached<T>(key: string, ttlMs: number): T | null {
  const entry = store.get(key);
  if (!entry || Date.now() - entry.timestamp > ttlMs) return null;
  return entry.data as T;
}

/** 写入缓存（记录当前时间戳）；`since` 之后发生过失效则丢弃，数据可能早于失效事件 */
export function setCached(key: string, data: unknown, since: number): void {
  if (since !== generation) return;
  store.set(key, { data, timestamp: Date.now() });
}

export interface SwrResult<T> {
  data: T;
  state: "HIT" | "STALE" | "MISS";
}

/**
 * 单值 SWR 缓存：`freshMs` 内直接命中；到 `staleMs` 之前先返回旧值并在后台刷新；
 * 并发回源只发一次；回源失败但有旧值时返回旧值。`force` 跳过缓存直接回源。
 */
export function createSwr<T>(load: () => Promise<T>, ttl: { freshMs: number; staleMs: number }) {
  let cached: { data: T; savedAt: number } | null = null;
  let inflight: Promise<T> | null = null;

  function refresh(): Promise<T> {
    inflight ??= load()
      .then((data) => {
        cached = { data, savedAt: Date.now() };
        return data;
      })
      .finally(() => {
        inflight = null;
      });
    return inflight;
  }

  return async (force = false): Promise<SwrResult<T>> => {
    const age = cached ? Date.now() - cached.savedAt : Infinity;
    if (cached && !force && age <= ttl.freshMs) return { data: cached.data, state: "HIT" };
    if (cached && !force && age <= ttl.staleMs) {
      refresh().catch((error: unknown) => console.error("[api-cache] background refresh failed", error));
      return { data: cached.data, state: "STALE" };
    }
    try {
      return { data: await refresh(), state: "MISS" };
    } catch (error) {
      if (cached) return { data: cached.data, state: "STALE" };
      throw error;
    }
  };
}

/** 清空全部 API 缓存并使进行中的回源作废（GitHub release webhook 触发） */
export function bustApiCaches(): void {
  generation++;
  store.clear();
}
