// 条目流的规则：标题与时间的取法、排序、按天分组、未读。
import type { RssItemDto, RssSourceDto } from "../../shared/protocol";
import { RSS_ITEM_STATUS } from "../../shared/protocol";

export type Day = "today" | "yesterday" | "thisWeek" | "older";

export type FeedEntry =
  | { kind: "day"; key: string; day: Day }
  /** `first`：当天的第一条，上方不画线。 */
  | { kind: "item"; key: string; item: RssItemDto; first: boolean };

export interface FeedOptions {
  /** 已去掉首尾空白；空串不搜索。 */
  query: string;
  oldestFirst: boolean;
  /** 不列出规则排除的与重复的剧集。 */
  hideFiltered: boolean;
  now: Date;
}

/** guid 只在一个源里唯一。 */
export const itemKey = (item: Pick<RssItemDto, "sourceId" | "guid">): string => `${item.sourceId}\n${item.guid}`;

/** 发布时间；源没有给出时用收录时间，条目才不会全部沉到最后。 */
export const itemTime = (item: Pick<RssItemDto, "pubDate" | "fetchedAt">): number => (item.pubDate > 0 ? item.pubDate : item.fetchedAt);

/** 没有标题时取链接里的文件名。查询串里可能有密钥，不显示。都没有时为空串。 */
export function itemTitle(item: Pick<RssItemDto, "title" | "enclosureUrl" | "link">): string {
  const title = item.title.trim();
  if (title !== "") return title;
  for (const url of [item.enclosureUrl, item.link]) {
    const path = /^[a-z][a-z\d+.-]*:\/\/[^/?#]+([^?#]*)/i.exec(url)?.[1] ?? "";
    const name = path.split("/").filter(Boolean).at(-1);
    if (name === undefined) continue;
    try {
      return decodeURIComponent(name);
    } catch {
      // 不是合法的百分号编码，照原样显示。
      return name;
    }
  }
  return "";
}

export const isPending = (item: RssItemDto): boolean => item.status === RSS_ITEM_STATUS.new;

/** 建立过任务，任务后来被删除也算。 */
export const wasDownloaded = (item: RssItemDto): boolean => item.status === RSS_ITEM_STATUS.downloaded;

/** 不需要用户操作：主机在下次更新时自己下载。 */
export const waitsForAuto = (item: RssItemDto, source: RssSourceDto | undefined): boolean =>
  isPending(item) && source !== undefined && source.autoDownload && source.enabled;

const isFiltered = (item: RssItemDto): boolean =>
  item.status === RSS_ITEM_STATUS.filtered || item.status === RSS_ITEM_STATUS.duplicateEpisode;

/** `since`：上次看过时最新一条的收录时间。 */
export const isUnread = (item: RssItemDto, since: number): boolean => isPending(item) && item.fetchedAt > since;

export const newestFetch = (items: readonly RssItemDto[]): number =>
  items.reduce((newest, item) => Math.max(newest, item.fetchedAt), 0);

/** 与下载历史的分组一致：一周从周一开始。 */
function dayOf(now: Date): (seconds: number) => Day {
  const startOf = (daysAgo: number) => new Date(now.getFullYear(), now.getMonth(), now.getDate() - daysAgo).getTime() / 1000;
  const today = startOf(0);
  const yesterday = startOf(1);
  const week = startOf((now.getDay() + 6) % 7);
  return (seconds) => {
    if (seconds >= today) return "today";
    if (seconds >= yesterday) return "yesterday";
    return seconds >= week ? "thisWeek" : "older";
  };
}

export function buildFeed(lists: readonly (readonly RssItemDto[])[], options: FeedOptions): FeedEntry[] {
  const needle = options.query.toLowerCase();
  const shown: RssItemDto[] = [];
  for (const items of lists) {
    for (const item of items) {
      if (options.hideFiltered && isFiltered(item)) continue;
      if (needle !== "" && !itemTitle(item).toLowerCase().includes(needle)) continue;
      shown.push(item);
    }
  }
  const direction = options.oldestFirst ? 1 : -1;
  shown.sort((a, b) => direction * (itemTime(a) - itemTime(b)));

  const bucket = dayOf(options.now);
  const entries: FeedEntry[] = [];
  let current: Day | null = null;
  for (const item of shown) {
    const day = bucket(itemTime(item));
    if (day !== current) entries.push({ kind: "day", key: `day:${day}`, day });
    entries.push({ kind: "item", key: itemKey(item), item, first: day !== current });
    current = day;
  }
  return entries;
}

/** 剧集键是「番名#集号」。 */
export function splitEpisode(key: string): { series: string; episode: string } | null {
  const at = key.lastIndexOf("#");
  return at < 0 ? null : { series: key.slice(0, at), episode: key.slice(at + 1) };
}
