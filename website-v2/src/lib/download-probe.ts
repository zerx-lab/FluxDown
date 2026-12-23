import { matchesAssetSize } from "./download-policy";

/** 镜像资产探测：HEAD 确认存在且大小一致；结果按资产缓存（存在 `presentTtlMs`、缺失 60s），并发请求合并。 */
export function createMirrorProbe(
  headUrl: (key: string) => string,
  request: (input: string, init: RequestInit) => Promise<Response> =
    (input, init) => fetch(input, init),
  now = Date.now,
  capacity = 256,
  presentTtlMs = 3_600_000,
) {
  const cache = new Map<string, { until: number; present: boolean }>();
  const inflight = new Map<string, Promise<boolean>>();
  return async (key: string, expectedSize: number): Promise<boolean> => {
    if (!Number.isSafeInteger(expectedSize) || expectedSize < 0) return false;
    const cacheKey = JSON.stringify([key, expectedSize]);
    const hit = cache.get(cacheKey);
    if (hit && now() < hit.until) return hit.present;
    const pending = inflight.get(cacheKey);
    if (pending) return pending;
    // 过载视作备用不可用，不再发起无界 HEAD 或保存无界 Promise。
    if (inflight.size >= capacity) return false;
    const work = Promise.resolve().then(async () => {
      let present = false;
      try {
        const response = await request(headUrl(key), {
          method: "HEAD",
          signal: AbortSignal.timeout(2500),
          redirect: "error",
        });
        present = matchesAssetSize(response, expectedSize);
      } catch {
        // 签名、超时、网络错误均按未验证对象处理。
      }
      cache.delete(cacheKey);
      while (cache.size >= capacity) cache.delete(cache.keys().next().value!);
      cache.set(cacheKey, {
        until: now() + (present ? presentTtlMs : 60_000), present,
      });
      return present;
    }).finally(() => inflight.delete(cacheKey));
    inflight.set(cacheKey, work);
    return work;
  };
}
