// 书签：只存在这台手机的偏好里，不上云，也不写日志；改了立即保存。
// 书签与历史用同一种写法，也在这里：一行一条 JSON，某一行损坏时只丢这一条。
import { untracked } from "nsh";
import { prefs } from "../../../store";
import { isPage, withoutLogin } from "../address";

export interface SavedPage {
  url: string;
  /** 网页没有标题时为空。 */
  title: string;
  /** 加入书签或最近一次访问的时刻，Unix 毫秒。 */
  at: number;
}

export const BOOKMARKS_KEY = "ui.browser.bookmarks";
export const MAX_TITLE = 200;

export const describePages = (pages: readonly SavedPage[]): string => pages.map((page) => JSON.stringify(page)).join("\n");

/** 同一网址只留第一条。 */
export function parsePages(text: string): SavedPage[] {
  const pages = new Map<string, SavedPage>();
  for (const line of text.split("\n")) {
    const page = pageOf(line);
    if (page !== null && !pages.has(page.url)) pages.set(page.url, page);
  }
  return [...pages.values()];
}

function pageOf(line: string): SavedPage | null {
  try {
    const { url, title, at } = JSON.parse(line) as Partial<Record<keyof SavedPage, unknown>>;
    if (typeof url !== "string" || !isPage(url) || typeof title !== "string" || typeof at !== "number") return null;
    return { url: withoutLogin(url), title, at };
  } catch {
    return null;
  }
}

/** 一个表情占两个编码单元，截断处剩下的半个要去掉。 */
export const titleOf = (title: string): string => title.trim().slice(0, MAX_TITLE).replace(/[\ud800-\udbff]$/, "");

// —— 书签 ——

/** 上次读到的内容与解析结果；内容没变就不重新解析。 */
let known: { text: string; pages: readonly SavedPage[] } = { text: "", pages: [] };

/** 新加的在前。 */
export function bookmarks(): readonly SavedPage[] {
  const text = prefs.get(BOOKMARKS_KEY, "");
  if (text !== known.text) known = { text, pages: parsePages(text) };
  return known.pages;
}

export function isBookmarked(url: string): boolean {
  const wanted = withoutLogin(url);
  return bookmarks().some((page) => page.url === wanted);
}

export function toggleBookmark(url: string, title: string): void {
  const wanted = withoutLogin(url);
  if (untracked(() => isBookmarked(wanted))) removeBookmark(wanted);
  else if (isPage(wanted)) putBookmark({ url: wanted, title: titleOf(title), at: Date.now() });
}

/** 加在最前；`index` 用来放回刚删掉的位置。 */
export function putBookmark(page: SavedPage, index = 0): void {
  const others = untracked(bookmarks).filter((item) => item.url !== page.url);
  writeBookmarks(others.toSpliced(index, 0, page));
}

export function renameBookmark(url: string, title: string): void {
  writeBookmarks(untracked(bookmarks).map((page) => (page.url === url ? { ...page, title: titleOf(title) } : page)));
}

export function removeBookmark(url: string): void {
  writeBookmarks(untracked(bookmarks).filter((page) => page.url !== url));
}

export function clearBookmarks(): void {
  writeBookmarks([]);
}

/** 存不进去时恢复原样，由壳层统一提示。 */
function writeBookmarks(pages: readonly SavedPage[]): void {
  known = { text: describePages(pages), pages };
  void prefs.set(BOOKMARKS_KEY, pages.length === 0 ? null : known.text);
}
