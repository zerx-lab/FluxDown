import { describe, expect, test } from "bun:test";
import { createXhrTagger } from "./xhr-tag";

const URL_ = "https://cdn.example.com/seg-1.m4s";

/**
 * 模拟阿里 baxia：页面脚本包装了 XHR 的属性，读任何一个都会回头读 `response`，
 * 而 `response` 又是扩展的读取钩子。
 */
function hookedXhr(body: unknown) {
  const calls: { response: unknown; url: string; ct: string; size: number }[] = [];
  const tagger = createXhrTagger(
    () => URL_,
    (response, url, ct, size) => calls.push({ response, url, ct, size }),
  );
  let reads = 0;
  const xhr = {
    get response(): unknown {
      if (++reads > 50) throw new Error("runaway recursion");
      tagger.tag(this as unknown as XMLHttpRequest, body);
      return body;
    },
    get readyState(): number {
      void this.response;
      return 4;
    },
    get responseURL(): string {
      void this.response;
      return `${URL_}?final`;
    },
    getResponseHeader(): string {
      void this.response;
      return "video/mp4";
    },
  };
  return { xhr, tagger, calls, reads: () => reads };
}

describe("createXhrTagger with page hooks that read response back", () => {
  test("text and JSON responses do not trigger the page's hooks", () => {
    for (const body of ["{}", { a: 1 }, null, ""]) {
      const { xhr, calls, reads } = hookedXhr(body);
      expect(xhr.response).toBe(body);
      expect(reads()).toBe(1);
      expect(calls).toEqual([]);
    }
  });

  test("a binary response is tagged exactly once, with the final URL and size", () => {
    for (const body of [new ArrayBuffer(8), new Blob(["12345678"])]) {
      const { xhr, calls } = hookedXhr(body);
      expect(xhr.response).toBe(body);
      expect(xhr.readyState).toBe(4);
      expect(calls).toEqual([{ response: body, url: `${URL_}?final`, ct: "video/mp4", size: 8 }]);
    }
  });

  test("a reused xhr is tagged again after open", () => {
    const { xhr, tagger, calls } = hookedXhr(new ArrayBuffer(8));
    void xhr.response;
    tagger.reset(xhr as unknown as XMLHttpRequest);
    void xhr.response;
    expect(calls).toHaveLength(2);
  });
});
