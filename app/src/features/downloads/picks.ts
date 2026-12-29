// 多选：选中了哪些行，它们现在是什么任务，「全选」包含哪些。换筛选后看不见的不再选中。
import { computed, effect, untracked } from "nsh";
import type { DownloadTaskView, RowKey } from "../../shared/downloads";
import { isLocalKey, localKey, taskIdOfKey } from "../../shared/downloads";
import type { TaskDto } from "../../shared/protocol";
import { usePageState } from "../../shell";
import { downloads, session } from "../../store";

/** 选中且仍然存在的任务。 */
export interface Picked {
  /** 当前主机上的。 */
  tasks: readonly TaskDto[];
  /** 下发到其他设备的。 */
  remote: readonly DownloadTaskView[];
}

/** 一次多选，从进入到退出；期间增减选中项仍是同一次。 */
export interface Round {
  readonly keys: ReadonlySet<RowKey>;
  /** 每次进入多选换一个。 */
  readonly id: object;
}

export interface Picks {
  active: () => boolean;
  /** 这一次多选的标识；没在多选时为 `null`。 */
  round: () => object | null;
  /** 给出的全部选中；任务组传它的全部成员。 */
  has: (keys: readonly RowKey[]) => boolean;
  /** 没在多选时，选中一行就进入多选。 */
  set: (keys: readonly RowKey[], on: boolean) => void;
  allSelected: () => boolean;
  setAll: (on: boolean) => void;
  picked: () => Picked;
  count: () => number;
  /** 取消选中 `keys`，不退出多选；已经不是 `round` 那一次时什么也不做。 */
  drop: (round: object, keys: Iterable<RowKey>) => void;
  start: () => void;
  stop: () => void;
}

const NOTHING: Picked = { tasks: [], remote: [] };

function resolve(keys: ReadonlySet<RowKey>): Picked {
  const { data } = session.current();
  const tasks: TaskDto[] = [];
  const remote: DownloadTaskView[] = [];
  for (const key of keys) {
    if (isLocalKey(key)) {
      const task = data.peekTask(taskIdOfKey(key));
      if (task !== undefined) tasks.push(task);
    } else {
      const view = downloads.view(key);
      if (view !== undefined) remote.push(view);
    }
  }
  return { tasks, remote };
}

/** 「全选」的范围：列表里的全部任务。条件容得下传输中的任务时，连同传输面板里的。 */
function range(): readonly RowKey[] {
  downloads.history();
  const { status, category, queueId, tag, deviceId } = downloads.filters();
  const unlimited = category === null && queueId === null && tag === null && deviceId === null;
  if (!unlimited || (status !== "all" && status !== "incomplete")) return downloads.keys();
  return onScreen();
}

/** 传输面板不受筛选影响，里面的任务始终看得见。 */
const onScreen = (): readonly RowKey[] => [...downloads.panel().map(localKey), ...downloads.keys()];

export function usePicks(): Picks {
  const current = usePageState<Round | null>("picked", () => null);
  const chosen = () => current()?.keys ?? null;
  const choose = (keys: ReadonlySet<RowKey>) => current.set({ keys, id: untracked(current)?.id ?? {} });
  const active = () => current() !== null;
  const stop = () => current.set(null);

  const picked = computed(() => {
    const keys = chosen();
    if (keys === null || keys.size === 0) return NOTHING;
    // 名单变化后重新核对，已经不在的任务不再计入。
    downloads.history();
    downloads.panel();
    return untracked(() => resolve(keys));
  });
  const count = () => picked().tasks.length + picked().remote.length;
  const allSelected = computed(() => {
    const keys = chosen();
    if (keys === null || keys.size === 0) return false;
    return range().every((key) => keys.has(key));
  });

  // 选中的任务都被删除后退出多选；用户自己取消到一个不剩时留在多选里。
  effect(() => {
    const keys = chosen();
    if (keys !== null && keys.size > 0 && count() === 0) untracked(stop);
  });

  let host = untracked(() => session.current());
  effect(() => {
    const now = session.current();
    if (now === host) return;
    host = now;
    untracked(stop);
  });

  // 任务很多时新列表要整理一会儿，期间屏幕上还是旧的；等它换上来再核对，选中的始终是看得见的。
  const criteria = () => Object.values(downloads.filters()).join("\n");
  let seen = untracked(() => ({ criteria: criteria(), rows: downloads.history() }));
  let refiltered = false;
  effect(() => {
    const next = { criteria: criteria(), rows: downloads.history() };
    refiltered ||= next.criteria !== seen.criteria;
    const arrived = next.rows !== seen.rows;
    seen = next;
    if (!refiltered || !arrived) return;
    refiltered = false;
    untracked(() => {
      const keys = chosen();
      if (keys === null || keys.size === 0) return;
      const kept = onScreen().filter((key) => keys.has(key));
      if (kept.length < keys.size) choose(new Set(kept));
    });
  });

  return {
    active,
    round: () => current()?.id ?? null,
    has: (keys) => {
      const picks = chosen();
      return picks !== null && keys.length > 0 && keys.every((key) => picks.has(key));
    },
    set: (keys, on) => {
      const next = new Set(untracked(chosen));
      for (const key of keys) {
        if (on) next.add(key);
        else next.delete(key);
      }
      choose(next);
    },
    allSelected,
    setAll: (on) => choose(new Set(on ? untracked(range) : [])),
    picked,
    count,
    drop: (round, keys) => {
      const now = untracked(current);
      if (now?.id !== round) return;
      const next = new Set(now.keys);
      for (const key of keys) next.delete(key);
      if (next.size < now.keys.size) choose(next);
    },
    start: () => choose(new Set()),
    stop,
  };
}
