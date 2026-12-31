// 外壳来问的两件事：本页的链接，以及 Service Worker 自己拼出来的下载。

import { parseContentDispositionFilename } from "../../../fluxDown/utils/filename";

/** 一条 `links:` 消息的字符上限。 */
const MAX_CHUNK = 256 * 1024;
const PREFIX = "links:";

/** 本页链接分成若干条消息，最后一条 `done: true`。单条就超限的链接丢掉。 */
export function linkReplies(id: number, links: readonly unknown[]): string[] {
  const out: string[] = [];
  const head = `${PREFIX}{"id":${JSON.stringify(id)},"links":[`;
  const tail = (done: boolean): string => `],"done":${done}}`;
  const room = MAX_CHUNK - head.length - tail(false).length;
  let chunk: string[] = [];
  let length = 0;
  for (const link of links) {
    const text = JSON.stringify(link);
    if (text.length > room) continue;
    if (chunk.length > 0 && length + 1 + text.length > room) {
      out.push(head + chunk.join(",") + tail(false));
      chunk = [];
      length = 0;
    }
    length += (chunk.length > 0 ? 1 : 0) + text.length;
    chunk.push(text);
  }
  out.push(head + chunk.join(",") + tail(true));
  return out;
}

export interface WorkerPage {
  /** 本页地址。 */
  href: string;
  /** 接管本页的 Service Worker 的作用域；没有被接管时为 undefined。 */
  scope(): Promise<string | undefined>;
  fetch: typeof fetch;
  /** 定时执行，返回撤销函数。 */
  after(run: () => void, ms: number): () => void;
}

/** 等响应头的时间。 */
const HEADERS_MS = 10_000;

/** 取到的内容；`unknown` 是本框架判断不了（跨源或没有被接管），要看别的框架；null 是取不到。 */
export type WorkerTake = { blob: Blob; name: string } | { unknown: true } | null;

/**
 * 用网页的 fetch 向 Service Worker 再要一次它拼的内容。外壳只在确认下载没有经过网络时才来问，响应本身分不出
 * 来源（Worker 拼的同源响应也是 `basic`）。只能取一次的（StreamSaver 一类）这时已经被删，拿到 404 或网页，取不到。
 * 要收正文时先调用 `pending`：大文件收得久，外壳不能当成没答复。
 */
export async function takeFromWorker(page: WorkerPage, url: string, pending: () => void = () => {}): Promise<WorkerTake> {
  const target = new URL(url);
  if (target.origin !== new URL(page.href).origin) return { unknown: true };
  // 读不到注册（沙箱里的框架）同样是判断不了。
  const scope = await page.scope().catch(() => undefined);
  if (scope === undefined || !page.href.startsWith(scope)) return { unknown: true };
  // 不能写成 page.fetch(…)：原生 fetch 换了接收者会抛 Illegal invocation。
  const { fetch: request } = page;
  const abort = new AbortController();
  const settled = page.after(() => abort.abort(), HEADERS_MS);
  let response: Response;
  try {
    response = await request(url, { credentials: "include", signal: abort.signal });
  } catch {
    return null;
  } finally {
    // 只限响应头：之后收正文多久都可以。
    settled();
  }
  const type = response.headers.get("content-type")?.split(";", 1)[0].trim().toLowerCase();
  if (!response.ok || type === "text/html") {
    // 不等正文。
    response.body?.cancel().catch(() => {});
    return null;
  }
  // fetch 给出的头是按字节的字符串。
  const disposition = response.headers.get("content-disposition") ?? "";
  const name = parseContentDispositionFilename(disposition, true, { host: target.hostname });
  pending();
  return { blob: await response.blob(), name };
}
