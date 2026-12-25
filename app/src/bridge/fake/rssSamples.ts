// 假外壳的订阅样例：一个源与它的三个条目，其中一个已下载。
import type { RssItemDto, RssSourceDto } from "../../shared/protocol";
import { RSS_ITEM_STATUS } from "../../shared/protocol";

const DAY = 86_400;

/** `now` 为 Unix 毫秒，下同。 */
export function sampleRssSource(now: number): RssSourceDto {
  const seconds = Math.floor(now / 1000);
  return {
    sourceId: "rss-releases",
    providerId: "rss",
    providerConfig: "",
    url: "https://releases.example.org/feed.xml",
    name: "发行版更新",
    enabled: true,
    autoDownload: false,
    startPaused: false,
    queueId: "",
    saveDir: "",
    intervalMinutes: 30,
    includePattern: "",
    excludePattern: "beta",
    useRegex: false,
    smartEpisode: false,
    sizeMinBytes: 0,
    sizeMaxBytes: 0,
    sendReferer: true,
    notifyOnDownload: true,
    maxPerFetch: 0,
    cookies: "",
    userAgent: "",
    proxyUrl: "",
    lastFetchAt: seconds - 600,
    lastSuccessAt: seconds - 600,
    lastError: "",
    failCount: 0,
    seeded: true,
    position: 0,
    updatedAt: seconds - 30 * DAY,
    unreadCount: 2,
  };
}

export function sampleRssItems(sourceId: string, now: number): RssItemDto[] {
  const seconds = Math.floor(now / 1000);
  return [0, 1, 2].map((index) => ({
    sourceId,
    guid: `item-${index}`,
    title: `ubuntu-26.04.${index + 1}-live-server-arm64.iso`,
    link: `https://releases.example.org/26.04.${index + 1}/`,
    enclosureUrl: `https://releases.example.org/26.04.${index + 1}/live-server-arm64.iso`,
    enclosureLength: 2_576_980_378,
    pubDate: seconds - index * DAY,
    fetchedAt: seconds - 600,
    status: index === 2 ? RSS_ITEM_STATUS.downloaded : RSS_ITEM_STATUS.new,
    taskId: index === 2 ? "t-iso" : "",
    episodeKey: "",
    reason: "",
  }));
}
