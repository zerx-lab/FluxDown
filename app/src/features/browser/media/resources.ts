// 各标签页发现的可下载资源，以及用户在资源面板里的勾选与画质。只在内存里，换页即清空。
import { batch } from "nsh";
import { KeyedSignal } from "../../../store/keyedSignal";
import type { PageEvents } from "../component";
import { identify, withoutPart } from "./family";
import { groupSources, leastLikely, type MediaItem, type Source, sourceOf } from "./grouping";

/** 一个标签页最多留这么多；`browser.download` 一次也只收这么多。 */
export const MAX_RESOURCES = 1000;

export interface PageMedia {
  readonly items: readonly MediaItem[];
  /** 勾选的条目。 */
  readonly picked: ReadonlySet<string>;
  /** 条目 → 用户选的画质（`Source.rendition`）；没选过就用最好的。 */
  readonly chosen: ReadonlyMap<string, string>;
}

const EMPTY: PageMedia = { items: [], picked: new Set(), chosen: new Map() };

type ResourceBatch = PageEvents["resources"];
type CachedResources = Pick<ResourceBatch, "documentId"> & { version: string | null; sources: Map<string, Source> };

const found = new Map<string, CachedResources>();
const receivers = new Map<string, (event: ResourceBatch) => void>();
const pages = new Map<string, PageMedia>();

const media = new KeyedSignal<string, PageMedia>((tabId) => pages.get(tabId) ?? EMPTY);
const counts = new KeyedSignal<string, number>((tabId) => {
  let count = 0;
  for (const item of pages.get(tabId)?.items ?? []) if (item.main && !item.protected) count += 1;
  return count;
});

function changed(tabId: string): void {
  batch(() => {
    media.refresh([tabId]);
    counts.refresh([tabId]);
  });
}

/** 挂载时取一次版本。新旧组件重叠时，旧组件迟到的事件和清理都不能覆盖新组件。 */
export function bindResources(tabId: string, requestReset: () => void) {
  const version = found.get(tabId)?.version ?? null;
  let latest = version;
  const receive = (event: ResourceBatch): void => {
    if (receivers.get(tabId) !== receive || (latest !== null && event.version <= latest)) return;
    latest = event.version;
    const cached = found.get(tabId);
    if (!event.reset && (!cached?.version || cached.documentId !== event.documentId || cached.version !== event.previousVersion)) {
      // 保留当前列表和勾选等全量校正，断档后的增量不能作为下一次挂载的凭据。
      if (cached) cached.version = null;
      requestReset();
      return;
    }
    receiveResources(tabId, event, cached);
  };
  receivers.set(tabId, receive);
  return {
    version,
    receive,
    detach() {
      if (receivers.get(tabId) === receive) receivers.delete(tabId);
    },
  };
}

function receiveResources(tabId: string, event: ResourceBatch, cached: CachedResources | undefined): void {
  const before = cached?.documentId === event.documentId ? cached.sources : undefined;
  const sources = event.reset || before === undefined ? new Map<string, Source>() : before;
  for (const resource of event.added) sources.set(resource.id, sourceOf(resource, before?.get(resource.id)));

  const { items: last, picked, chosen } = (before && pages.get(tabId)) ?? EMPTY;
  let items = groupSources(sources.values(), last);
  if (sources.size > MAX_RESOURCES) {
    trim(sources, items, picked);
    items = groupSources(sources.values(), items);
  }
  pages.set(tabId, { items, ...kept(items, picked, chosen) });
  found.set(tabId, { documentId: event.documentId, version: event.version, sources });
  changed(tabId);
}

/** 先丢没有列出来的（重复的签名、另有未加密版本的），再丢最不像主要内容的。 */
function trim(sources: Map<string, Source>, items: readonly MediaItem[], picked: ReadonlySet<string>): void {
  const listed = new Set(items.flatMap((item) => item.sources));
  for (const [id, source] of sources) {
    if (sources.size <= MAX_RESOURCES) return;
    if (!listed.has(source)) sources.delete(id);
  }
  for (const id of leastLikely(items, picked, sources.size - MAX_RESOURCES)) sources.delete(id);
}

/** 已经没有的、变成受保护的：对应的勾选作废。按条目记，外壳把子清单并进主清单时勾选还在。 */
function kept(
  items: readonly MediaItem[],
  picked: ReadonlySet<string>,
  chosen: ReadonlyMap<string, string>,
): Pick<PageMedia, "picked" | "chosen"> {
  if (picked.size === 0 && chosen.size === 0) return { picked, chosen };
  const usable = new Set(items.filter((item) => !item.protected).map((item) => item.key));
  return {
    picked: [...picked].every((key) => usable.has(key)) ? picked : new Set([...picked].filter((key) => usable.has(key))),
    chosen: [...chosen.keys()].every((key) => usable.has(key)) ? chosen : new Map([...chosen].filter(([key]) => usable.has(key))),
  };
}

/** 标签页已关闭：不再保留它的资源与勾选。 */
export function forgetTab(tabId: string): void {
  receivers.delete(tabId);
  if (!found.delete(tabId)) return;
  pages.delete(tabId);
  changed(tabId);
}

/** 资源按钮上的数字：可下载的主要内容，不含「其他」与受保护的。 */
export const resourceCount = (tabId: string): number => counts.read(tabId);

export const mediaOf = (tabId: string | null): PageMedia => (tabId === null ? EMPTY : media.read(tabId));

/** 这一项要下载的画质。 */
export function chosenSource(page: PageMedia, item: MediaItem): Source {
  const chosen = page.chosen.get(item.key);
  const best = item.sources[0];
  if (best === undefined) throw new Error("条目没有来源");
  return item.sources.find(({ rendition }) => rendition === chosen) ?? best;
}

/** 网页上这个地址对应的资源，签名变了也认得；没有列出来的（如另有未加密版本的）也能找到。 */
export function sourceAt(tabId: string, url: string): Source | undefined {
  const match = (sources: readonly Source[]) =>
    sources.find(({ resource }) => resource.url === url) ??
    sources.find(({ resource: { kind }, identity }) => identify({ url, kind }).rendition === identity.rendition);
  // 先在列出来的里找：网络请求里单独看到的画面轨没有声音，不能拿它代替带音轨的那一项。
  return match(mediaOf(tabId).items.flatMap((item) => item.sources)) ?? match([...(found.get(tabId)?.sources.values() ?? [])]);
}

const renditions = (urls: readonly string[], kind: "video" | "audio"): ReadonlySet<string> =>
  new Set(urls.map((url) => identify({ url, kind }).rendition));

/**
 * 正在播放的视频给出的几个地址对应哪些条目。画面的地址最准（几个视频可能共用一条音轨），
 * 认不到才认音轨的。认出了视频就不算单独的音频条目：按的是视频上的按钮。
 */
export function itemsAt(tabId: string, urls: readonly string[]): MediaItem[] {
  const { items } = mediaOf(tabId);
  const targets = urls.map(withoutPart);
  const video = renditions(targets, "video");
  const audio = renditions(targets, "audio");
  // 独立条目自己的地址只认它本身：别的条目（可能来自广告框架）把它报成音轨不算数。
  const owned = new Set(
    items.flatMap((item) => item.sources.flatMap(({ resource, identity }) => (resource.standalone ? [identity.rendition] : []))),
  );
  const sounds = targets.filter(
    (url) => !owned.has(identify({ url, kind: "video" }).rendition) && !owned.has(identify({ url, kind: "audio" }).rendition),
  );
  const claimable = renditions(sounds, "audio");
  // 地址一字不差的认不到，才按去掉签名后的内容认。
  const tests: ((source: Source) => boolean)[] = [
    ({ resource }) => resource.kind !== "audio" && targets.includes(resource.url),
    ({ resource }) => targets.includes(resource.url) || (resource.audioUrl !== null && sounds.includes(resource.audioUrl)),
    ({ resource, identity }) => resource.kind !== "audio" && video.has(identity.rendition),
    ({ resource, identity, audioAddress }) =>
      (resource.kind === "audio" && audio.has(identity.rendition)) || (audioAddress !== null && claimable.has(audioAddress)),
  ];
  for (const test of tests) {
    const matched = items.filter((item) => item.sources.some(test));
    if (matched.length === 0) continue;
    const videos = matched.filter((item) => item.kind !== "audio");
    return videos.length > 0 ? videos : matched;
  }
  return [];
}

/**
 * 点了视频上的按钮，这一项要下载哪一档：平常是选定的画质。网页分组的几档只有配同一条音轨的才确定是
 * 同一个视频，否则下载正在播放的那一档。
 */
export function tappedSource(page: PageMedia, item: MediaItem, urls: readonly string[]): Source {
  const chosen = chosenSource(page, item);
  const targets = urls.map(withoutPart);
  const video = renditions(targets, "video");
  const playing =
    item.sources.find(({ resource }) => targets.includes(resource.url)) ??
    item.sources.find(({ identity }) => video.has(identity.rendition));
  if (playing === undefined) return chosen;
  const sameVideo =
    (chosen.resource.group === null && playing.resource.group === null) ||
    (chosen.audioAddress !== null && chosen.audioAddress === playing.audioAddress);
  // 正在播放的是主框架自己的，不换成只有子框架报过的那一档：组名和音轨地址它都能照抄。
  return sameVideo && (chosen.resource.standalone || !playing.resource.standalone) ? chosen : playing;
}

function update(tabId: string, change: (page: PageMedia) => Partial<PageMedia>): void {
  const page = pages.get(tabId);
  if (page === undefined) return;
  pages.set(tabId, { ...page, ...change(page) });
  changed(tabId);
}

export function pick(tabId: string, keys: Iterable<string>, on: boolean): void {
  update(tabId, ({ picked }) => {
    const next = new Set(picked);
    for (const key of keys) {
      if (on) next.add(key);
      else next.delete(key);
    }
    return { picked: next };
  });
}

export const clearPicked = (tabId: string): void => update(tabId, () => ({ picked: new Set() }));

/** 选了画质就是要下载它，同时勾上。 */
export function chooseSource(tabId: string, key: string, rendition: string): void {
  update(tabId, ({ picked, chosen }) => ({ picked: new Set(picked).add(key), chosen: new Map(chosen).set(key, rendition) }));
}
