// 提交前向主机查询：文件名与大小、重复与同名文件。只作提示，查不到不影响下载。
import type { Accessor } from "nsh";
import { computed, effect, signal, untracked } from "nsh";
import type { LinkProbeResult } from "../../shared/protocol";
import type { TargetSession } from "../../store";

export type Lookup<R> =
  | { state: "idle" }
  | { state: "waiting" }
  | { state: "done"; result: R }
  | { state: "failed" };

/** 内容停止变化后查一次；内容又变了就丢弃旧结果。在组件体内调用。 */
export function useLookup<P, R>(params: () => P | null, run: (params: P) => Promise<R>, delayMs: number): Accessor<Lookup<R>> {
  const lookup = signal<Lookup<R>>({ state: "idle" });
  // 主机推送会让依赖频繁重算，参数没变就不重新查。
  const wanted = computed(() => JSON.stringify(params()));
  effect(() => {
    const request = JSON.parse(wanted()) as P | null;
    if (request === null) {
      lookup.set({ state: "idle" });
      return;
    }
    let current = true;
    lookup.set({ state: "waiting" });
    const settle = (next: Lookup<R>) => {
      if (current) lookup.set(next);
    };
    const timer = setTimeout(() => {
      run(request).then(
        (result) => settle({ state: "done", result }),
        () => settle({ state: "failed" }),
      );
    }, delayMs);
    return () => {
      current = false;
      clearTimeout(timer);
    };
  });
  return lookup;
}

/** 停止变化一会儿之后的值；变化期间保持上一个。在组件体内调用。 */
export function useSettled<T>(value: () => T, delayMs: number): Accessor<T> {
  const settled = signal<{ value: T }>({ value: untracked(value) });
  effect(() => {
    const next = value();
    const timer = setTimeout(() => settled.set({ value: next }), delayMs);
    return () => clearTimeout(timer);
  });
  return () => settled().value;
}

const PLAYLIST_TYPES: ReadonlySet<string> = new Set([
  "application/vnd.apple.mpegurl",
  "application/x-mpegurl",
  "application/mpegurl",
  "audio/mpegurl",
  "audio/x-mpegurl",
]);

/** 主机确认是文件时问到的名字与大小。问到的是网页时不采用：多半是登录页，不是用户要的文件。 */
export const probedFile = (lookup: Lookup<LinkProbeResult> | null): LinkProbeResult | null =>
  lookup?.state === "done" && lookup.result.verdict === "resource" ? lookup.result : null;

/** 主机确认是网页而不是文件（DESIGN §16.1）。不是文件的还有图片、文本与 JSON，那些不算。 */
export function isWebPage(lookup: Lookup<LinkProbeResult> | null): boolean {
  if (lookup?.state !== "done" || lookup.result.verdict !== "notResource") return false;
  const { mime } = lookup.result;
  return mime === "text/html" || mime === "application/xhtml+xml";
}

/** 没有 `.m3u8` 后缀的播放列表只能从类型认出，不看是不是文件。 */
export const isPlaylistProbe = (lookup: Lookup<LinkProbeResult>): boolean =>
  lookup.state === "done" && PLAYLIST_TYPES.has(lookup.result.mime);

/** 主机按路径后缀当作视频流的链接，规则同 `native/engine/src/url_kind.rs`。 */
export const isPlaylistUrl = (url: string): boolean => /^https?:\/\/[^?#]*\.m3u8?(?:$|[?#])/i.test(url);

/** 已经载入的下载列表里有哪些链接：链接 -> 任务 id。 */
export function listedTasks(data: TargetSession["data"], urls: readonly string[]): ReadonlyMap<string, string> {
  const wanted = new Set(urls);
  const found = new Map<string, string>();
  for (const { taskId, url, originUrl } of untracked(() => data.current)?.daemon.tasks ?? []) {
    if (wanted.has(url)) found.set(url, taskId);
    else if (wanted.has(originUrl)) found.set(originUrl, taskId);
  }
  return found;
}
