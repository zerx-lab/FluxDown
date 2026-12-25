// 地址栏的输入：是网址就打开，是下载链接就交给新建下载，其余用搜索引擎搜索。
import type { MessageKey } from "../../i18n";
import { startsWithLink } from "../../shared/links";

/** 搜索引擎；名字用词条，品牌名各语言写法不同。 */
export const ENGINES = {
  bing: { label: "appBrowserEngineBing", url: "https://www.bing.com/search?q=" },
  google: { label: "appBrowserEngineGoogle", url: "https://www.google.com/search?q=" },
  baidu: { label: "appBrowserEngineBaidu", url: "https://www.baidu.com/s?wd=" },
  duckduckgo: { label: "appBrowserEngineDuckDuckGo", url: "https://duckduckgo.com/?q=" },
  sogou: { label: "appBrowserEngineSogou", url: "https://www.sogou.com/web?query=" },
} as const satisfies Record<string, { label: MessageKey; url: string }>;

export type EngineId = keyof typeof ENGINES;

export const ENGINE_IDS = Object.keys(ENGINES) as EngineId[];

export type Destination =
  | { kind: "page"; url: string }
  /** `magnet:`、`ftp:` 等网页打不开的链接。 */
  | { kind: "download"; url: string }
  | { kind: "search"; url: string };

const SCHEME = /^([a-z][a-z0-9+.-]*):/i;
/** 不带协议的网址：域名、IPv4、IPv6 或 localhost，可带端口与路径。 */
const BARE_HOST = /^(?:localhost|\[[0-9a-f:.]+\]|\d{1,3}(?:\.\d{1,3}){3}|(?:[\p{L}\p{N}](?:[\p{L}\p{N}-]*[\p{L}\p{N}])?\.)+\p{L}[\p{L}\p{N}-]*[\p{L}\p{N}])(?::\d{1,5})?(?:[/?#]\S*)?$/iu;
/** 局域网与本机地址通常没有证书，直接用 HTTP。 */
const LOCAL_HOST = /^(?:localhost|127\.|10\.|192\.168\.|169\.254\.|172\.(?:1[6-9]|2\d|3[01])\.|\[(?:::1|f[cde]))/i;

export function destinationOf(input: string, engine: EngineId): Destination | null {
  const text = input.trim();
  if (text === "") return null;
  if (isPage(text)) return { kind: "page", url: text };
  if (!/\s/.test(text)) {
    if (BARE_HOST.test(text)) return { kind: "page", url: `${LOCAL_HOST.test(text) ? "http" : "https"}://${text}` };
    if (startsWithLink(text)) return { kind: "download", url: text };
  }
  return { kind: "search", url: ENGINES[engine].url + encodeURIComponent(text) };
}

/** 网页能打开的完整网址。 */
export function isPage(url: string): boolean {
  if (/\s/.test(url)) return false;
  const scheme = SCHEME.exec(url)?.[1]?.toLowerCase();
  return (scheme === "http" || scheme === "https") && hostOf(url) !== "";
}

/** 主机名加端口，不含账号；不是网址时为空。反斜杠与斜杠一样结束主机名，和 WebView 实际打开的一致。 */
export function hostOf(url: string): string {
  return /^https?:\/\/(?:[^/?#\\]*@)?(\[[^\]]+\](?::\d+)?|[^/?#\\]+)/i.exec(url)?.[1]?.toLowerCase() ?? "";
}

/** 去掉网址里的账号与密码；凡是要存下来的网址都先经过它。 */
export const withoutLogin = (url: string): string => url.replace(/^(https?:\/\/)[^/?#\\]*@/i, "$1");

/** 地址胶囊与列表里的写法。 */
export const siteOf = (url: string): string => hostOf(url).replace(/^www\./, "");

/** 列表第二行：站点加路径，不带协议、参数与锚点。 */
export function shortUrl(url: string): string {
  const path = url.replace(/^https?:\/\/[^/?#\\]*/i, "").replace(/[?#].*$/, "").replace(/\/$/, "");
  return siteOf(url) + decoded(path);
}

function decoded(text: string): string {
  try {
    return decodeURIComponent(text);
  } catch {
    return text;
  }
}
