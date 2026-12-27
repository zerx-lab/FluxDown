// 各标签页发现的可下载资源，以及用户在资源面板里的勾选与画质。只在内存里，换页即清空。
import { batch } from "nsh";
import { KeyedSignal } from "../../../store/keyedSignal";
import type { PageEvents } from "../component";
import { identify } from "./family";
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

/** 标签页 → 资源 id → 资源，按发现的先后。 */
const found = new Map<string, Map<string, Source>>();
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

export function receiveResources(tabId: string, event: PageEvents["resources"]): void {
  const before = found.get(tabId);
  const sources = event.reset || before === undefined ? new Map<string, Source>() : before;
  for (const resource of event.added) sources.set(resource.id, sourceOf(resource, before?.get(resource.id)));
  found.set(tabId, sources);

  // 换了网页时给出的全是新资源；收回子清单、网页组件重建时，原来的多数还在。
  const moved = event.reset && !event.added.some(({ id }) => before?.has(id));
  const { items: last, picked, chosen } = (moved ? undefined : pages.get(tabId)) ?? EMPTY;
  let items = groupSources(sources.values(), last);
  if (sources.size > MAX_RESOURCES) {
    trim(sources, items, picked);
    items = groupSources(sources.values(), items);
  }
  pages.set(tabId, { items, ...kept(items, picked, chosen) });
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
  const sources = [...(found.get(tabId)?.values() ?? [])];
  return (
    sources.find(({ resource }) => resource.url === url) ??
    sources.find(({ resource: { kind }, rendition }) => identify({ url, kind }).rendition === rendition)
  );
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
