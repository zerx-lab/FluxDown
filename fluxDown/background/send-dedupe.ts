/**
 * 自动拦截发送的短窗去重（#1048）。
 *
 * 部分 Chromium 分支对一次点击会产生两个 download item（第二个是无 Referer 的 `Sec-Fetch-Dest: empty`
 * 重发），按 download id 的互斥拦不住，于是同一 URL 被投递两次：第二个任务只剩默认 UA，
 * 对需要来源页鉴权的站点会下到错误页。
 *
 * 同一 key 在「发送进行中」或「成功 / 投递不确定后的窗口期内」再次发送，直接复用第一次的结果。
 * 明确失败的结果不缓存，后续发送可以重试。
 */

interface Entry<T> {
  promise: Promise<T>;
  /** 发送落定的时间；undefined = 仍在发送中。 */
  settledAt?: number;
}

interface DedupeOutcome {
  success: boolean;
  deliveryUncertain?: true;
}

export interface SendDeduper<T extends DedupeOutcome> {
  /** 复用窗口内的发送结果，否则调用 `send`。`reused` 表示命中了去重。 */
  run(key: string, send: () => Promise<T>): { promise: Promise<T>; reused: boolean };
}

export function createSendDeduper<T extends DedupeOutcome>(
  windowMs: number,
  now: () => number = Date.now,
): SendDeduper<T> {
  const entries = new Map<string, Entry<T>>();

  const prune = (at: number): void => {
    for (const [key, entry] of entries) {
      if (entry.settledAt !== undefined && at - entry.settledAt >= windowMs) entries.delete(key);
    }
  };

  return {
    run(key, send) {
      const at = now();
      prune(at);
      const hit = entries.get(key);
      if (hit) return { promise: hit.promise, reused: true };

      const entry = { promise: undefined as unknown as Promise<T> } as Entry<T>;
      const forget = (): void => {
        if (entries.get(key) === entry) entries.delete(key);
      };
      // send() 同步段内就占位：onCreated / onDeterminingFilename 同一 tick 到达的第二次调用也能命中。
      entry.promise = send().then(
        (outcome) => {
          if (outcome.success || outcome.deliveryUncertain) entry.settledAt = now();
          else forget();
          return outcome;
        },
        (error: unknown) => {
          forget();
          throw error;
        },
      );
      entries.set(key, entry);
      return { promise: entry.promise, reused: false };
    },
  };
}

/** Distinct bodies or request headers can produce distinct downloads at the same endpoint. */
export function interceptDedupeKey(url: string, record?: {
  method?: string;
  body?: unknown;
  sentHeaders?: { headers: Record<string, string> };
}): string {
  return JSON.stringify([record?.method ?? "GET", url, record?.body ?? null, record?.sentHeaders?.headers ?? null]);
}
