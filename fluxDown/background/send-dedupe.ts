/**
 * 自动拦截发送的短窗去重（#1048）。
 *
 * 部分 Chromium 分支对一次点击会产生两个 download item（第二个是无 Referer 的 `Sec-Fetch-Dest: empty`
 * 重发），按 download id 的互斥拦不住，于是同一 URL 被投递两次：第二个任务只剩默认 UA，
 * 对需要来源页鉴权的站点会下到错误页。
 *
 * 同一 key 在「发送进行中」或「成功后窗口期内」再次发送，直接复用第一次的结果：调用方
 * 照常取消这个多余的下载项，不再发第二个请求。失败结果不缓存，后续发送可以重试。
 */

interface Entry<T> {
  promise: Promise<T>;
  /** 成功落定的时间；undefined = 仍在发送中。 */
  settledAt?: number;
}

export interface SendDeduper<T extends { success: boolean }> {
  /** 复用窗口内的发送结果，否则调用 `send`。`reused` 表示命中了去重。 */
  run(key: string, send: () => Promise<T>): { promise: Promise<T>; reused: boolean };
  has(key: string): boolean;
}

export function createSendDeduper<T extends { success: boolean }>(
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
    has(key) {
      prune(now());
      return entries.has(key);
    },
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
          if (outcome.success) entry.settledAt = now();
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

/** 先绑定事务，再取消各下载项；最先取消成功的一项负责投递及失败回退。 */
export function createCancellationDeduper(windowMs: number, now: () => number = Date.now) {
  interface Capture {
    cancelling: number;
    result?: Promise<void>;
    expiresAt?: number;
  }

  const captures = new Map<string, Capture>();
  const forget = (key: string, capture: Capture) => {
    if (captures.get(key) === capture) captures.delete(key);
  };
  const find = (key: string): Capture | undefined => {
    const capture = captures.get(key);
    if (capture?.expiresAt !== undefined && now() >= capture.expiresAt) {
      forget(key, capture);
      return undefined;
    }
    return capture;
  };

  return {
    has(key: string): boolean {
      return find(key) !== undefined;
    },
    async run(
      key: string,
      cancel: () => Promise<boolean>,
      intercept: () => Promise<void>,
    ): Promise<boolean> {
      // 已消费的事务在匹配时同步检查窗口；这里不再重查时钟，避免跨过边界重新认领。
      const existing = captures.get(key);
      const capture: Capture = existing ?? { cancelling: 0 };
      if (!existing) captures.set(key, capture);
      capture.cancelling++;
      try {
        if (!await cancel()) return false;
        // 已绑定的下载项在自己的 cancel 落定后仍复用此结果（包括失败），
        // 即使期间发送去重项或这里的短窗索引已经过期。
        capture.result ??= Promise.resolve().then(intercept).finally(() => {
          capture.expiresAt = now() + windowMs;
          setTimeout(() => forget(key, capture), windowMs);
        });
      } finally {
        if (--capture.cancelling === 0 && !capture.result) forget(key, capture);
      }
      await capture.result;
      return true;
    },
  };
}
