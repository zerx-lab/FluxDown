/**
 * `/api/activity` 的浏览器端读取:工作看板、首页首屏与引导共用同一份 sessionStorage 缓存,
 * 首页看过之后进入 /activity 可以立即显示。
 */
import type { ActivityPayload } from "./activity";
import { withBase } from "./base";

const CACHE_KEY = "fd:activity:workboard:v2";
const CACHE_TTL_MS = 5 * 60 * 1000;

interface CacheRecord {
  savedAt: number;
  data: ActivityPayload;
}

export function readActivityCache(): { data: ActivityPayload; fresh: boolean } | null {
  if (typeof window === "undefined") return null;
  try {
    const raw = window.sessionStorage.getItem(CACHE_KEY);
    if (!raw) return null;
    const parsed = JSON.parse(raw) as CacheRecord;
    if (!parsed?.data || typeof parsed.savedAt !== "number") return null;
    return { data: parsed.data, fresh: Date.now() - parsed.savedAt <= CACHE_TTL_MS };
  } catch {
    return null;
  }
}

/** 请求最新数据并写入缓存;失败时抛出服务端给的原因。 */
export async function fetchActivity(): Promise<ActivityPayload> {
  const res = await fetch(withBase("/api/activity"));
  const json = (await res.json()) as ActivityPayload & { error?: string };
  if (!res.ok) throw new Error(json.error || `HTTP ${res.status}`);
  try {
    const record: CacheRecord = { savedAt: Date.now(), data: json };
    window.sessionStorage.setItem(CACHE_KEY, JSON.stringify(record));
  } catch {
    // 隐私模式或配额已满:不缓存
  }
  return json;
}

let pending: Promise<ActivityPayload> | null = null;

/** 缓存新鲜就用缓存,否则请求;同一页面内的并发调用合并为一次请求。 */
export function loadActivity(): Promise<ActivityPayload> {
  const cached = readActivityCache();
  if (cached?.fresh) return Promise.resolve(cached.data);
  pending ??= fetchActivity().finally(() => {
    pending = null;
  });
  return pending;
}
