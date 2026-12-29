// 输入页列出什么：第一行是回车会做的事，下面是「粘贴并打开」，或对得上的书签与历史。
import { type Destination, destinationOf, type EngineId, isPage, shortUrl } from "../address";
import type { SavedPage } from "./library";

export type Suggestion =
  /** 回车会做的事；有输入时总在第一行。 */
  | { kind: "go"; key: string; to: Destination }
  | { kind: "paste"; key: string }
  | { kind: "header"; key: string; list: "bookmarks" | "recent" }
  | { kind: "page"; key: string; page: SavedPage; bookmarked: boolean };

/** 没有输入时只列前几条，其余靠输入找到。 */
const IDLE_BOOKMARKS = 6;
const IDLE_VISITS = 20;
/** 匹配的最多列这么多，再多就接着输入；完整的列表在「书签与历史」。 */
const MAX_MATCHES = 50;

const pageRow = (page: SavedPage, bookmarked: boolean): Suggestion => ({
  kind: "page",
  key: `${bookmarked ? "bookmark" : "visit"}:${page.url}`,
  page,
  bookmarked,
});

/** 还没有改动输入框时：不重复列出正在看的网页。 */
export function idleSuggestions(
  to: Destination | null,
  current: string | null,
  bookmarks: readonly SavedPage[],
  visits: readonly SavedPage[],
): Suggestion[] {
  const rows: Suggestion[] = to === null ? [] : [{ kind: "go", key: "go", to }];
  rows.push({ kind: "paste", key: "paste" });
  if (bookmarks.length > 0) {
    rows.push({ kind: "header", key: "header:bookmarks", list: "bookmarks" });
    for (const page of bookmarks.slice(0, IDLE_BOOKMARKS)) rows.push(pageRow(page, true));
  }
  // 多取一条，去掉正在看的网页后仍有这么多。
  const recent = visits.slice(0, IDLE_VISITS + 1).filter((page) => page.url !== current).slice(0, IDLE_VISITS);
  if (recent.length > 0) {
    rows.push({ kind: "header", key: "header:recent", list: "recent" });
    for (const page of recent) rows.push(pageRow(page, false));
  }
  return rows;
}

export function typedSuggestions(
  to: Destination,
  query: string,
  bookmarks: readonly SavedPage[],
  visits: readonly SavedPage[],
): Suggestion[] {
  return [{ kind: "go", key: "go", to }, ...matchPages(query, bookmarks, visits)];
}

/** 小写后的可搜文字。 */
interface Folded {
  site: string;
  /** 站点加路径，与列表第二行相同。 */
  address: string;
  title: string;
}

/** 每个条目只算一次；条目不会原地修改，改了就是新对象。 */
const foldedPages = new WeakMap<SavedPage, Folded>();

function foldedOf(page: SavedPage): Folded {
  let folded = foldedPages.get(page);
  if (folded === undefined) {
    const address = shortUrl(page.url).toLowerCase();
    folded = { site: address.split("/", 1)[0] ?? "", address, title: page.title.toLowerCase() };
    foldedPages.set(page, folded);
  }
  return folded;
}

/** 与列表第二行同样的写法，才对得上也能高亮：不带协议、`www.` 与末尾的斜杠。 */
export const searchable = (query: string): string =>
  query
    .trim()
    .toLowerCase()
    .replace(/^https?:\/\//, "")
    .replace(/^www\./, "")
    .replace(/\/$/, "");

/** 站点名对得上的在前，其次是路径与标题；同等时书签在前，然后是最近访问的。 */
function matchPages(query: string, bookmarks: readonly SavedPage[], visits: readonly SavedPage[]): Suggestion[] {
  const whole = searchable(query);
  const words = whole.split(/\s+/);
  const ranks: Suggestion[][] = [[], [], [], []];
  const seen = new Set<string>();
  const collect = (pages: readonly SavedPage[], bookmarked: boolean) => {
    for (const page of pages) {
      if (seen.has(page.url)) continue;
      const rank = rankOf(foldedOf(page), whole, words);
      if (rank === null) continue;
      seen.add(page.url);
      ranks[rank]?.push(pageRow(page, bookmarked));
    }
  };
  collect(bookmarks, true);
  collect(visits, false);
  return ranks.flat().slice(0, MAX_MATCHES);
}

function rankOf({ site, address, title }: Folded, whole: string, words: readonly string[]): number | null {
  if (address.startsWith(whole)) return 0;
  if (site.includes(whole)) return 1;
  if (address.includes(whole) || title.includes(whole)) return 2;
  return words.every((word) => address.includes(word) || title.includes(word)) ? 3 : null;
}

/** 分享文字里的网址；全角标点不属于网址。 */
const LINK_IN_TEXT = /https?:\/\/[^\s<>"，。；：！？、（）【】《》「」“”]+/i;

/**
 * 「粘贴并打开」去哪里；分享文字取其中第一个网址。
 * 没有链接时为 null：剪贴板里可能是密码，不能不经用户看过就发给搜索引擎。
 */
export function pastedDestination(text: string, engine: EngineId): Destination | null {
  const whole = destinationOf(text, engine);
  if (whole !== null && whole.kind !== "search") return whole;
  const link = LINK_IN_TEXT.exec(text)?.[0].replace(/[.,;:!?'"]+$/, "") ?? "";
  return isPage(link) ? { kind: "page", url: link } : null;
}
