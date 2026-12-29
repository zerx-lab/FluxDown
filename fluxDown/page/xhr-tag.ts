/**
 * MAIN world 的 XHR 二进制响应打标（纯函数，依赖全部注入，便于单测）。
 *
 * 铁律：`response` 的读取钩子里，登记之前不得读 xhr 的任何属性。页面可能也包装了 XHR 原型：阿里 baxia
 * 安全 SDK 的 `readyState` getter 会回头读 `response`，两边互相触发，每次读取都递归到栈溢出，
 * 溢出又被两边的 try/catch 吞掉，整页冻结十几秒（阿里云百炼控制台）。
 */

export type XhrTagSink = (response: ArrayBuffer | Blob, url: string, ct: string, byteLength: number) => void;

export interface XhrTagger {
  /** 同一对象发起新请求（open）：清除上一次响应的登记。 */
  reset(xhr: XMLHttpRequest): void;
  /** 读到 `response` 时调用；每次请求的二进制响应只打标一次。 */
  tag(xhr: XMLHttpRequest, response: unknown): void;
}

/** `urlOf` 返回 open 时记下的请求地址，未知返回 undefined / 空串。 */
export function createXhrTagger(urlOf: (xhr: XMLHttpRequest) => string | undefined, sink: XhrTagSink): XhrTagger {
  const tagged = new WeakSet<XMLHttpRequest>();
  return {
    reset(xhr) {
      tagged.delete(xhr);
    },
    tag(xhr, response) {
      // 规范保证 ArrayBuffer / Blob 只在请求完成后返回，不必（也不得）再读 readyState 确认
      const isBuffer = response instanceof ArrayBuffer;
      if (!isBuffer && !(response instanceof Blob)) return;
      if (tagged.has(xhr)) return;
      const url = urlOf(xhr);
      if (!url) return;
      // 先登记：下面读响应头 / 地址时页面的钩子可能重入本函数
      tagged.add(xhr);
      const ct = xhr.getResponseHeader("content-type") || "";
      sink(response, xhr.responseURL || url, ct, isBuffer ? response.byteLength : response.size);
    },
  };
}
