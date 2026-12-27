// 防吸血名单与事件的分页读取：看着时定期更新，展开过的内容一直保留。
import type { Accessor } from "nsh";
import { signal, untracked } from "nsh";
import { GUARD_PAGE_SIZE } from "../../../shared/settings";
import { usePoll } from "../task/poll";

/** 协议单次最多返回的条数。 */
const MAX_LIMIT = 500;
const POLL_MS = 10_000;

interface Page<T> {
  total: number;
  items: T[];
}

export interface Feed<T> {
  /** 第一次读到之前为 null。 */
  items: Accessor<readonly T[] | null>;
  total: Accessor<number>;
  error: Accessor<unknown>;
  hasMore: Accessor<boolean>;
  loadingMore: Accessor<boolean>;
  more: () => void;
  reload: () => void;
}

/** 在组件体内调用。`filter` 变化时从第一页重新读取。 */
export function useFeed<T>(filter: () => string, fetchPage: (offset: number, limit: number) => Promise<Page<T>>): Feed<T> {
  const wanted = signal(GUARD_PAGE_SIZE);
  let current = "";
  const load = async (key: string): Promise<Page<T>> => {
    if (key !== current) {
      current = key;
      wanted.set(GUARD_PAGE_SIZE);
    }
    const goal = untracked(wanted);
    const items: T[] = [];
    for (;;) {
      const page = await fetchPage(items.length, Math.min(MAX_LIMIT, goal - items.length));
      items.push(...page.items);
      if (page.items.length === 0 || items.length >= goal || items.length >= page.total) return { total: page.total, items };
    }
  };
  const poll = usePoll(filter, load, POLL_MS);
  const count = () => poll.data()?.items.length ?? 0;
  const total = () => poll.data()?.total ?? 0;
  return {
    items: () => poll.data()?.items ?? null,
    total,
    error: poll.error,
    hasMore: () => count() < total(),
    loadingMore: () => poll.data() !== null && poll.error() === null && count() < Math.min(wanted(), total()),
    more: () => {
      wanted.set(untracked(count) + GUARD_PAGE_SIZE);
      poll.refresh();
    },
    reload: poll.refresh,
  };
}
