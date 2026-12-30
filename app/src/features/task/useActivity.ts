// 任务日志：先取最近一页，向前可以继续翻；新记录由主机推送，断线或回到页面后补取一次。
import type { Accessor } from "nsh";
import { computed, effect, signal, untracked } from "nsh";
import { ActivityFeed } from "../../shared/downloads";
import type { TaskActivityDto, TaskActivityPage } from "../../shared/protocol";
import { reasonOf, usePageActive, usePageHost } from "../../shell";

interface State {
  /** 旧的在前。 */
  entries: readonly TaskActivityDto[];
  loaded: boolean;
  hasOlder: boolean;
  /** 更早的记录已被主机清理。 */
  truncated: boolean;
  /** 没有取到的原因。 */
  failure: string | null;
}

export interface Activity {
  state: Accessor<State>;
  entries: Accessor<readonly TaskActivityDto[]>;
  loadOlder: () => void;
  retry: () => void;
  /** 全部记录（旧的在前），还没翻到的页另外取，不改动界面上的列表。取不到时拒绝。 */
  all: () => Promise<readonly TaskActivityDto[]>;
}

const EMPTY: State = { entries: [], loaded: false, hasOlder: false, truncated: false, failure: null };

const sameEntries = (left: readonly TaskActivityDto[], right: readonly TaskActivityDto[]): boolean =>
  left.length === right.length && left[0]?.id === right[0]?.id && left.at(-1)?.id === right.at(-1)?.id;

/** 在组件体内调用；页面不显示或主机断开时停止。 */
export function useActivity(taskId: () => string): Activity {
  const { data, rpc, name } = usePageHost();
  const state = signal<State>(EMPTY);
  const active = usePageActive();
  let feed: ActivityFeed | null = null;
  let feedOf = "";
  let olderWanted = false;

  const publish = (current: ActivityFeed, failure: string | null) => {
    const before = untracked(state);
    const entries = current.entries();
    state.set({
      entries: sameEntries(before.entries, entries) ? before.entries : entries,
      loaded: current.loaded(),
      hasOlder: current.hasOlder(),
      truncated: current.retainedRange().truncated,
      failure,
    });
  };

  const next = (current: ActivityFeed) => {
    const ticket = current.begin();
    if (ticket !== null || !olderWanted || current.isLoading()) return ticket;
    current.loadOlder();
    const older = current.begin();
    olderWanted = older !== null;
    return older;
  };

  const pump = async (): Promise<void> => {
    const current = feed;
    if (current === null) return;
    for (let ticket = next(current); ticket !== null; ticket = next(current)) {
      let page: TaskActivityPage | null = null;
      let failure: string | null = null;
      try {
        page = await rpc.daemon.task.activity(ticket.query);
      } catch (error) {
        failure = reasonOf(error, untracked(name));
      }
      // 作废的查询不算数；翻旧页被作废时 `olderWanted` 还在，补取之后重新翻。
      if (feed !== current || !current.finish(ticket, page)) return;
      if (ticket.fetch === "before") olderWanted = false;
      publish(current, failure);
    }
  };

  /** 还没回来的查询作废：它可能是断线之前发出的。 */
  const refresh = () => {
    feed?.reconnect();
    void pump();
  };

  effect(() => {
    const id = taskId();
    if (!active() || data.readonly()) return;
    untracked(() => {
      if (feed === null || feedOf !== id) {
        feed = new ActivityFeed(id);
        feedOf = id;
        olderWanted = false;
        state.set(EMPTY);
      }
      refresh();
    });
    return data.journal.on(id, (entries) => {
      if (entries === null || feed === null) {
        refresh();
        return;
      }
      for (const entry of entries) feed.add(entry);
      publish(feed, untracked(state).failure);
    });
  });

  return {
    state,
    entries: computed(() => state().entries),
    loadOlder: () => {
      const current = untracked(state);
      if (!current.hasOlder) return;
      olderWanted = true;
      // 失败过的那次查询要先放行。
      feed?.retry();
      if (current.failure !== null) state.set({ ...current, failure: null });
      void pump();
    },
    retry: refresh,
    all: async () => {
      const id = untracked(taskId);
      const { entries, hasOlder } = untracked(state);
      const older: TaskActivityDto[][] = [];
      let before = hasOlder ? entries[0]?.id : undefined;
      while (before !== undefined) {
        const page = await rpc.daemon.task.activity({ taskId: id, beforeId: before, afterId: null, limit: 0 });
        older.push(page.entries);
        before = page.hasMore ? page.entries[0]?.id : undefined;
      }
      return older.length === 0 ? entries : older.reverse().flat().concat(entries);
    },
  };
}
