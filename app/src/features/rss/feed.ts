// 各订阅源的条目与已读位置。
// 「已读」只记在本机：主机的 `readAll` 会把等待自动下载的条目改成已忽略，不能因为看了一眼就调用。
import { batch, cleanup, computed, effect, signal, untracked } from "nsh";
import type { RssItemDto, RssSourceDto } from "../../shared/protocol";
import { loadItems } from "../../shared/rss";
import { appVisible } from "../../shell";
import { daemonField, prefs, session } from "../../store";
import { startClock } from "./clock";
import { isUnread, newestFetch } from "./model";

export interface SourceItems {
  /** 取得时的连接与修订号；与现在不同就要重取。 */
  stamp: string;
  /** 重取期间与失败后保留旧条目；一次都没取到时为 `null`。 */
  items: readonly RssItemDto[] | null;
  error: unknown;
}

/** 同时进行的读取数。 */
const MAX_LOADS = 3;
const NO_SOURCES: readonly RssSourceDto[] = [];

const cache = signal<ReadonlyMap<string, SourceItems>>(new Map());
const followers = signal<readonly (() => readonly string[])[]>([]);
const loadingNow = new Set<string>();
let hostId = "";
let live = false;
let connection = 0;

export const rssSources = (): readonly RssSourceDto[] => daemonField("rssSources") ?? NO_SOURCES;
export const rssSource = (sourceId: string): RssSourceDto | undefined => rssSources().find((source) => source.sourceId === sourceId);
export const sourceItems = (sourceId: string): SourceItems | undefined => cache().get(sourceId);

export const findItem = (sourceId: string, guid: string): RssItemDto | undefined =>
  sourceItems(sourceId)?.items?.find((item) => item.guid === guid);

// —— 已读 ——

const seenKey = () => `mobile.rss.seen.${session.hostId()}`;

/** 每个源看过的最新一条的收录时间，Unix 秒，主机的时钟。 */
export const seen = computed((): Readonly<Record<string, number>> => {
  const text = prefs.get(seenKey(), "");
  return text === "" ? {} : (JSON.parse(text) as Record<string, number>);
});

/** 主机的计数包含看过但没有处理的条目，看过之后又更新过的源要取回条目才数得准。 */
const needsCount = (source: RssSourceDto): boolean => {
  const since = seen()[source.sourceId] ?? 0;
  return source.unreadCount > 0 && since > 0 && source.lastSuccessAt > since;
};

export function unreadOf(source: RssSourceDto, since = seen()[source.sourceId] ?? 0): number {
  if (source.unreadCount === 0) return 0;
  if (since === 0) return source.unreadCount;
  return sourceItems(source.sourceId)?.items?.filter((item) => isUnread(item, since)).length ?? 0;
}

export const unreadTotal = (): number => rssSources().reduce((total, source) => total + unreadOf(source), 0);

/** 这些源里已取到的条目都看过了。 */
export function markSeen(sourceIds: readonly string[]): void {
  const before = seen();
  const newer = sourceIds.flatMap((id): [string, number][] => {
    const newest = newestFetch(sourceItems(id)?.items ?? []);
    return newest > (before[id] ?? 0) ? [[id, newest]] : [];
  });
  if (newer.length === 0) return;
  const known = rssSources().flatMap(({ sourceId }): [string, number][] => {
    const at = before[sourceId];
    return at === undefined ? [] : [[sourceId, at]];
  });
  void prefs.set(seenKey(), JSON.stringify(Object.fromEntries([...known, ...newer])));
}

// —— 读取 ——

/** 组件在时让这些源的条目保持最新；在组件体内调用。 */
export function followItems(sourceIds: () => readonly string[]): void {
  untracked(() => followers.update((all) => [...all, sourceIds]));
  cleanup(() => followers.update((all) => all.filter((item) => item !== sourceIds)));
}

/** 读取失败后不自动重试，由用户决定。 */
export function retryItems(sourceIds: readonly string[]): void {
  cache.update((all) => {
    const next = new Map(all);
    for (const id of sourceIds) {
      const entry = next.get(id);
      if (entry !== undefined) next.set(id, { ...entry, stamp: "", error: null });
    }
    return next;
  });
  untracked(pump);
}

const stampOf = (sourceId: string): string => `${connection}:${daemonField("rssItemRevisions")?.[sourceId] ?? 0}`;

function wanted(): ReadonlySet<string> {
  const known = new Set(rssSources().map((source) => source.sourceId));
  const followed = followers().flatMap((read) => read());
  const counted = rssSources().filter(needsCount).map((source) => source.sourceId);
  return new Set([...followed, ...counted].filter((id) => known.has(id)));
}

function pump(): void {
  if (!live || !appVisible()) return;
  for (const id of wanted()) {
    if (loadingNow.size >= MAX_LOADS) return;
    const stamp = stampOf(id);
    if (cache().get(id)?.stamp !== stamp && !loadingNow.has(`${connection}:${id}`)) void load(id, stamp);
  }
}

async function load(sourceId: string, stamp: string): Promise<void> {
  const mine = connection;
  const ticket = `${mine}:${sourceId}`;
  loadingNow.add(ticket);
  const store = (items: readonly RssItemDto[] | null, error: unknown) => {
    if (mine !== connection) return;
    cache.update((all) => new Map(all).set(sourceId, { stamp, items: items ?? all.get(sourceId)?.items ?? null, error }));
  };
  try {
    // 途中换了连接就不再取后面的页；`store` 同样丢掉这次的结果。
    store(await loadItems(sourceId, session.rpc.daemon.rss.getItems, () => mine !== connection), null);
  } catch (error) {
    store(null, error);
  } finally {
    loadingNow.delete(ticket);
    untracked(pump);
  }
}

/** 立即重取一个源的条目；没取到或途中换了连接时为 `false`。 */
export async function reloadItems(sourceId: string): Promise<boolean> {
  const mine = connection;
  await load(sourceId, untracked(() => stampOf(sourceId)));
  return mine === connection && untracked(() => sourceItems(sourceId))?.error === null;
}

/** 登记时调用一次。标签角标要在订阅页打开之前就能算。 */
export function startFeed(): void {
  startClock();
  effect(() => {
    const host = session.hostId();
    const connected = !session.readonly();
    appVisible();
    wanted();
    daemonField("rssItemRevisions");
    untracked(() =>
      batch(() => {
        if (host !== hostId) cache.set(new Map());
        // 断线期间的变化没有推送，重新连上后修订号可能重新计起。
        if (host !== hostId || (connected && !live)) connection += 1;
        hostId = host;
        live = connected;
        pump();
      }),
    );
  });
}
