// 下载页的「历史」与传输面板的名单。历史是传输中以外的任务，按筛选、排序、分组整理成行。
// 顺序最多每 2 秒变一次，手指按住列表期间不变；进度变化不重排，只更新对应的行。
import { batch, cleanup, computed, effect, signal, untracked } from "nsh";
import { language } from "../i18n";
import type { DownloadStatusFilter, DownloadTaskView, GroupTally, RowKey } from "../shared/downloads";
import {
  buildRemoteView,
  categoriesFromPreference,
  CategoryIndex,
  currentDeviceId,
  isLocalKey,
  localKey,
  matchesQuery,
  taskIdOfKey,
  visibleRemoteTasks,
} from "../shared/downloads";
import type { AgentSnapshot, TaskDto } from "../shared/protocol";
import { TASK_STATUS } from "../shared/protocol";
import { tablesLoading } from "../shared/reducer";
import type { DevicePrefs } from "./devicePrefs";
import type { DownloadFilters, DownloadOrder, Tallied } from "./downloadOptions";
import { GROUP_BY_OPTIONS, NO_FILTERS, SORT_DIRS, SORT_KEY_OPTIONS, STATUS_STATES } from "./downloadOptions";
import type { IndexInput } from "./historyIndex";
import { HistoryIndex } from "./historyIndex";
import type { HistoryList } from "./historyList";
import { listOf } from "./historyList";
import type { HostSession } from "./hostSession";
import { KeyedSignal } from "./keyedSignal";
import { Landing } from "./landing";
import { sameData } from "./sameData";
import type { Sessions } from "./session";
import { sliceTimer } from "./slices";

const REORDER_MS = 2000;

export type GroupSummary = Omit<GroupTally, "speed">;

/** 输入与上次相同就沿用上次的结果。 */
function memoLast<A extends readonly unknown[], R>(
  compute: (...args: A) => R,
  same: (previous: unknown, next: unknown) => boolean = Object.is,
): (...args: A) => R {
  let last: { args: A; result: R } | null = null;
  return (...args) => {
    const previous = last;
    if (previous !== null && args.every((arg, index) => same(previous.args[index], arg))) return previous.result;
    const result = compute(...args);
    last = { args, result };
    return result;
  };
}

function summarize(tally: GroupTally | undefined): GroupSummary | undefined {
  if (tally === undefined) return undefined;
  const { total, completed, failed, downloading, pending, paused, downloaded, totalBytes } = tally;
  return { total, completed, failed, downloading, pending, paused, downloaded, totalBytes };
}

/** 每个对象只算一次；对象没换，结果也是同一个。 */
function oncePer<T extends object, R extends object | string>(compute: (item: T) => R): (item: T) => R {
  const results = new WeakMap<T, R>();
  return (item) => {
    let result = results.get(item);
    if (result === undefined) results.set(item, (result = compute(item)));
    return result;
  };
}

/** 搜索范围同网页端：名称、地址（含站点）、标签。 */
const searchTextOf = oncePer((task: TaskDto) =>
  [task.fileName, task.url, ...(task.properties?.tags ?? [])].join("\n").toLowerCase(),
);

const remoteViewOf = oncePer(buildRemoteView);

export class Downloads {
  private readonly sessions: Sessions;
  private readonly prefs: DevicePrefs;
  private readonly rows = signal<HistoryList>(listOf([]));
  private readonly arranged = signal(false);
  private readonly landing = new Landing();
  /** 分类、队列、标签与设备属于选它们时的那台主机。 */
  private readonly chosen = signal({ hostId: "", filters: NO_FILTERS });
  private readonly collapsed = signal<ReadonlySet<string>>(new Set());
  private readonly held = signal(false);
  private readonly followers = signal(0);

  private host: HostSession | null = null;
  private index = new HistoryIndex();
  private source: Pick<IndexInput, "tasks" | "remote" | "recipe"> | null = null;
  /** 现有的行出自哪一版索引、哪些分组折叠着。 */
  private shown: { version: number; collapsed: ReadonlySet<string> } | null = null;
  private readonly sequences = new WeakMap<HistoryList, readonly RowKey[]>();
  /** 有一段时间没有更新过：期间完成的任务不再经过面板。 */
  private settle = true;
  /** 已经整理过的重新同步，见 `Projection.resyncs`。 */
  private resyncs = 0;
  /** 上一次有行换位置、或有任务落进历史的时刻。 */
  private movedAt = Number.NEGATIVE_INFINITY;
  private timer: ReturnType<typeof setTimeout> | undefined;

  private readonly counts = new KeyedSignal<Tallied, number>((state) => this.index.counts[state]);
  private readonly summaries = new KeyedSignal<string, GroupSummary | undefined>(
    (groupId) => summarize(this.index.tally(groupId)),
    sameData,
  );
  private readonly remoteViews = new KeyedSignal<RowKey, DownloadTaskView | undefined>((key) =>
    this.index.remoteView(key),
  );

  constructor(sessions: Sessions, prefs: DevicePrefs) {
    this.sessions = sessions;
    this.prefs = prefs;
    const followed = computed(() => this.followers() > 0);
    effect(() => {
      if (followed()) this.update();
      else this.rest();
    });
  }

  /**
   * 在用到这里数据的组件里调用一次：组件存在且 `visible()` 为真时保持更新，否则不计算。
   * 没有组件调用时，`history`、`panel`、`count`、`group` 停在最后一次的结果。
   */
  follow(visible: () => boolean): void {
    effect(() => {
      if (!visible()) return;
      this.followers.update((count) => count + 1);
      cleanup(() => this.followers.update((count) => count - 1));
    });
  }

  /** 列表的行；行、顺序或分组变化时换一个新的，用 `row.key` 作标识。 */
  history(): HistoryList {
    return this.rows();
  }

  /** 列表还没整理完；此时没有行不等于没有任务。 */
  loading(): boolean {
    return !this.arranged();
  }

  /**
   * 传输面板的任务 id：正在传输的，加上刚完成、还没落进历史的（留在原位）。
   * 离开这里与出现在 `history` 是同一次更新；「几个任务」这类数字用 `transfers().count`。
   */
  panel(): readonly string[] {
    return this.landing.ids();
  }

  /** 一行的内容，本机与远端任务通用；只在这一行变化时更新。 */
  view(key: RowKey): DownloadTaskView | undefined {
    return isLocalKey(key) ? this.sessions.current().data.taskView(taskIdOfKey(key)) : this.remoteViews.read(key);
  }

  /** 任务组全部成员的汇总，不受筛选影响。 */
  group(groupId: string): GroupSummary | undefined {
    return this.summaries.read(groupId);
  }

  /** 某个状态的任务数，含传输中的，不受其他筛选影响；状态的含义同 `DownloadFilters`。 */
  count(status: DownloadStatusFilter): number {
    return STATUS_STATES[status].reduce((sum, state) => sum + this.counts.read(state), 0);
  }

  /** 列表里全部任务的键，按显示顺序；任务组展开为成员。「全选」用。 */
  keys(): readonly RowKey[] {
    const list = this.rows();
    const known = this.sequences.get(list);
    if (known !== undefined) return known;
    const keys: RowKey[] = [];
    for (const row of list) {
      if (row.type === "task") keys.push(row.key);
      else if (row.type === "group") for (const key of row.orderedKeys()) keys.push(key);
    }
    this.sequences.set(list, keys);
    return keys;
  }

  filters(): DownloadFilters {
    const { hostId, filters } = this.chosen();
    return hostId === this.sessions.hostId() ? filters : { ...NO_FILTERS, status: filters.status };
  }

  setFilters(change: Partial<DownloadFilters>): void {
    this.chosen.set({ hostId: this.sessions.hostId(), filters: { ...this.filters(), ...change } });
  }

  clearFilters(): void {
    this.setFilters(NO_FILTERS);
  }

  order(): DownloadOrder {
    return {
      groupBy: this.prefs.choice("ui.downloads.group_by", GROUP_BY_OPTIONS, "date"),
      sortKey: this.prefs.choice("ui.downloads.sort_key", SORT_KEY_OPTIONS, "completed_at"),
      sortDir: this.prefs.choice("ui.downloads.sort_dir", SORT_DIRS, "desc"),
    };
  }

  setOrder(change: Partial<DownloadOrder>): void {
    const { groupBy, sortKey, sortDir } = { ...this.order(), ...change };
    void this.prefs.setAll({
      "ui.downloads.group_by": groupBy,
      "ui.downloads.sort_key": sortKey,
      "ui.downloads.sort_dir": sortDir,
    });
  }

  /** 折叠或展开一个分组标题。 */
  toggleBucket(key: string): void {
    this.collapsed.update((collapsed) => {
      const next = new Set(collapsed);
      if (!next.delete(key)) next.add(key);
      return next;
    });
  }

  /** 手指按下时传真、抬起时传假。 */
  hold(held: boolean): void {
    this.held.set(held);
  }

  /** 按名称、地址、站点与标签找任务，后加的在前。扫一遍全表，不随任务变化更新；调用的组件也要 `follow`。 */
  search(text: string, limit: number): readonly RowKey[] {
    const query = text.trim().toLowerCase();
    const snapshot = this.host?.data.current ?? null;
    if (query === "" || snapshot === null) return [];
    const found: RowKey[] = [];
    const { tasks } = snapshot.daemon;
    for (let at = tasks.length - 1; at >= 0 && found.length < limit; at -= 1) {
      if (searchTextOf(tasks[at]).includes(query)) found.push(localKey(tasks[at].taskId));
    }
    for (const view of this.remote(snapshot.remoteTasks, snapshot.session, snapshot.cloudDevices)) {
      if (found.length >= limit) break;
      if (matchesQuery(view, query)) found.push(view.key);
    }
    return found;
  }

  /** 看不见时不更新，但也不让换掉的任务留在内存里：换了主机就清空，重新同步时跟上一次。 */
  private rest(): void {
    clearTimeout(this.timer);
    const host = this.sessions.current();
    if (host !== this.host) this.reset(host);
    else if (host.data.resyncs() !== this.resyncs && this.source !== null) untracked(() => this.update());
    this.settle = true;
  }

  private update(): void {
    const host = this.sessions.current();
    const snapshot = host.data.snapshot();
    const filters = this.filters();
    const order = this.order();
    if (host !== this.host) this.reset(host);
    // 第一次载入分页的任务表，收满之前没有任务可排。
    if (snapshot === null || (tablesLoading(snapshot.daemon) && snapshot.daemon.tasks.length === 0)) return;
    const { daemon } = snapshot;
    const resyncs = host.data.resyncs();
    const settle = this.settle || resyncs !== this.resyncs;
    this.settle = false;
    this.resyncs = resyncs;
    this.source = {
      tasks: daemon.tasks,
      remote: this.remote(snapshot.remoteTasks, snapshot.session, snapshot.cloudDevices),
      recipe: {
        ...filters,
        ...order,
        categories: this.categories(snapshot.preferences.values["custom_categories"]),
        groups: daemon.groups,
        queues: daemon.queues,
        language: language(),
        today: new Date().toDateString(),
      },
    };
    this.advance(host, this.source, settle);
  }

  /**
   * 推进整理。一段做不完就让出线程，随后从停下的地方继续；做完才换上新的行。
   * `settle`：已完成的任务不在面板里停留。
   */
  private advance(
    host: HostSession,
    source: Pick<IndexInput, "tasks" | "remote" | "recipe">,
    settle = false,
  ): void {
    clearTimeout(this.timer);
    const resume = (delayMs: number): void => {
      this.timer = setTimeout(() => batch(() => this.advance(host, source)), delayMs);
    };
    const { index, landing } = this;
    const now = Date.now();
    const held = this.held();
    const collapsed = this.collapsed();
    const reopensAt = this.movedAt + REORDER_MS;
    const holding = held || now < reopensAt;

    const isCompleted = (id: string): boolean => host.data.peekTask(id)?.status === TASK_STATUS.completed;
    const landed = landing
      .update(host.data.transfers.ids(), isCompleted, { now, open: !holding && !index.busy, settle })
      .some(isCompleted);
    const { moves } = index;
    const done = index.update({ ...source, panel: landing.current, holding, held }, sliceTimer());
    if (landed || index.moves !== moves) this.movedAt = now;
    if (!done) {
      resume(0);
      return;
    }

    if (this.shown?.version !== index.version || this.shown.collapsed !== collapsed) {
      this.shown = { version: index.version, collapsed };
      this.rows.set(index.list(collapsed));
    }
    this.refresh();
    this.arranged.set(true);

    const landsAt = landing.dueAt();
    if (held || (landsAt === null && !index.waiting)) return;
    // 换位置与落下合在一次，列表只动一下。
    resume(Math.max(0, landsAt ?? 0, this.movedAt + REORDER_MS) - now);
  }

  private refresh(): void {
    this.counts.refresh(null);
    this.summaries.refresh(null);
    this.remoteViews.refresh(null);
  }

  private reset(host: HostSession): void {
    this.host = host;
    this.index = new HistoryIndex();
    this.source = null;
    this.shown = null;
    this.settle = true;
    this.movedAt = Number.NEGATIVE_INFINITY;
    clearTimeout(this.timer);
    this.landing.clear();
    this.refresh();
    this.arranged.set(false);
    this.rows.set(listOf([]));
  }

  /** 任何一项偏好变化都会换掉整份偏好；分类本身没变就不重排。 */
  private readonly categories = memoLast(
    (preference: unknown) => new CategoryIndex(categoriesFromPreference(preference)),
    sameData,
  );

  private readonly remote = memoLast(
    (
      tasks: AgentSnapshot["remoteTasks"],
      session: AgentSnapshot["session"],
      devices: AgentSnapshot["cloudDevices"],
    ): readonly DownloadTaskView[] =>
      visibleRemoteTasks(tasks, currentDeviceId(session, devices)).map((task) => remoteViewOf(task)),
  );
}
