// 对条目与订阅源的写操作。都发给发起时的那台主机：确认框开着、请求途中都可能换主机，而同步来的订阅在各主机上 id 相同。
import { batch, computed, effect, signal, untracked } from "nsh";
import { Haptics } from "nsh/mobile";
import { native } from "../../bridge";
import { t } from "../../i18n";
import type { RssItemDto, RssSourceDto } from "../../shared/protocol";
import { METHOD, RSS_ITEM_STATUS } from "../../shared/protocol";
import { actOnItems, sourceDisplayName } from "../../shared/rss";
import { appVisible, confirm, type PageHost, toast } from "../../shell";
import { session } from "../../store";
import { findItem, reloadItems } from "./feed";
import { itemKey, wasDownloaded } from "./model";
import { hostFailure, onHost } from "./text";

function withEntry<V>(map: ReadonlyMap<string, V>, key: string, value: V | undefined): ReadonlyMap<string, V> {
  const next = new Map(map);
  if (value === undefined) next.delete(key);
  else next.set(key, value);
  return next;
}

/** `host`：命令发给了哪台主机；与主机无关的操作不给。 */
export function reportFailure(error: unknown, host?: PageHost, reason?: string): void {
  Haptics.notification("error");
  toast.show({ tone: "error", text: hostFailure(error, host, reason) });
}

// —— 条目 ——

export type ItemAction = "download" | "ignore";

interface Work {
  hostId: string;
  action: ItemAction;
  /** 发起时的样子；条目变了才算有结果。 */
  before: RssItemDto;
  /** 主机接受命令后已经等了多久，毫秒。 */
  waited: number;
}

interface Problem {
  work: Work;
  text: string;
}

/** 主机接受命令后还要取下载文件、建任务。取一次最多 30 秒，自动代理会换线路再取一次。 */
const RESULT_MS = 75_000;
const TICK_MS = 1000;

const work = signal<ReadonlyMap<string, Work>>(new Map());
/** 主机已接受、还没有判断结果的。 */
const waiting = signal<ReadonlyMap<string, Work>>(new Map());
const problems = signal<ReadonlyMap<string, Problem>>(new Map());
const anyWaiting = computed(() => waiting().size > 0);

const workKey = (hostId: string, item: Pick<RssItemDto, "sourceId" | "guid">): string => `${hostId}\n${itemKey(item)}`;

function finished(item: RssItemDto, { action, before }: Work): boolean {
  if (action === "ignore") return item.status !== before.status;
  return (item.status === RSS_ITEM_STATUS.downloaded && item.taskId !== before.taskId) || (item.reason !== "" && item.reason !== before.reason);
}

export function itemBusy(item: RssItemDto): boolean {
  const current = work().get(workKey(session.hostId(), item));
  return current !== undefined && !finished(item, current);
}

/** 这个条目上一次操作没有成功的原因；之后有了结果就不再显示。 */
export function itemProblem(item: RssItemDto): string | null {
  const problem = problems().get(workKey(session.hostId(), item));
  return problem === undefined || finished(item, problem.work) ? null : problem.text;
}

/** 等够时间仍没有结果的：先重取条目再下结论，推送可能还没到。没取到时不下结论。 */
async function judge(due: ReadonlyMap<string, Work>): Promise<void> {
  waiting.update((all) => new Map([...all].filter(([key]) => !due.has(key))));
  const hostId = untracked(() => session.hostId());
  const sourceIds = new Set([...due.values()].filter((item) => item.hostId === hostId).map((item) => item.before.sourceId));
  const loaded = new Set<string>();
  await Promise.all(
    [...sourceIds].map(async (sourceId) => {
      if (await reloadItems(sourceId)) loaded.add(sourceId);
    }),
  );
  batch(() => {
    for (const [key, current] of due) {
      if (untracked(work).get(key) !== current) continue;
      work.update((all) => withEntry(all, key, undefined));
      const { sourceId, guid } = current.before;
      if (current.action !== "download" || current.hostId !== hostId || !loaded.has(sourceId)) continue;
      const latest = untracked(() => findItem(sourceId, guid));
      if (latest !== undefined && !finished(latest, current)) {
        problems.update((all) => withEntry(all, key, { work: current, text: t("appRssNotCreated") }));
      }
    }
  });
}

/** 登记时调用一次。只计算看得见且连着主机的时间，其余时候收不到结果。 */
export function watchResults(): void {
  effect(() => {
    if (!anyWaiting() || !appVisible() || session.readonly()) return undefined;
    const timer = setInterval(() => {
      const due = new Map<string, Work>();
      for (const [key, current] of untracked(waiting)) {
        current.waited += TICK_MS;
        if (current.waited >= RESULT_MS) due.set(key, current);
      }
      if (due.size > 0) void judge(due);
    }, TICK_MS);
    return () => clearInterval(timer);
  });
}

/** 下载按订阅源成批发，忽略逐条发；失败写在各自的行里，多条时另报合计。只有主机接受了的才继续等结果。 */
export async function runItems(host: PageHost, items: readonly RssItemDto[], action: ItemAction): Promise<void> {
  const { hostId } = host;
  const todo = untracked(() => items.filter((item) => !itemBusy(item)));
  if (todo.length === 0) return;
  const started = new Map(todo.map((before): [string, Work] => [workKey(hostId, before), { hostId, action, before, waited: 0 }]));
  work.update((all) => new Map([...all, ...started]));
  problems.update((all) => new Map([...all].filter(([key]) => !started.has(key))));
  const bySource = new Map<string, string[]>();
  for (const { sourceId, guid } of todo) {
    const guids = bySource.get(sourceId);
    if (guids === undefined) bySource.set(sourceId, [guid]);
    else guids.push(guid);
  }
  let failed = 0;
  let failure: unknown = null;
  /** 主机没有全部接受、回执又说不出是哪几条的。 */
  const unconfirmed = new Map<string, Work>();
  for (const [sourceId, guids] of bySource) {
    /** 当前这一批没有收到回执的原因。 */
    let thrown: unknown = null;
    const result = await actOnItems(
      sourceId,
      guids,
      action,
      async (params) => {
        try {
          return await host.rpc.daemon.rss.itemAction(params);
        } catch (error) {
          thrown = failure = error;
          throw error;
        }
      },
      (sent, complete) => {
        const rows = sent.map((guid): [string, Work] => {
          const key = workKey(hostId, { sourceId, guid });
          return [key, started.get(key)!];
        });
        if (complete) {
          waiting.update((all) => new Map([...all, ...rows]));
        } else if (thrown === null) {
          for (const [key, current] of rows) unconfirmed.set(key, current);
        } else {
          const text = hostFailure(thrown, host);
          thrown = null;
          batch(() => {
            work.update((all) => {
              const next = new Map(all);
              for (const [key] of rows) next.delete(key);
              return next;
            });
            problems.update((all) => new Map([...all, ...rows.map(([key, current]): [string, Problem] => [key, { work: current, text }])]));
          });
        }
      },
    );
    failed += result.failed;
  }
  // 按主机现在的条目分出哪几条没有建成任务。
  if (unconfirmed.size > 0) await judge(unconfirmed);
  const batched = todo.length > 1;
  const summary = t("rssBatchResult", { done: todo.length - failed, failed });
  if (failed === 0) {
    if (!batched) return;
    Haptics.notification("success");
    toast.show({ text: onHost(host, summary) });
  } else if (batched) {
    Haptics.notification("error");
    toast.show({ tone: "error", text: onHost(host, summary) });
  } else if (untracked(() => session.hostId()) === hostId) {
    Haptics.notification("error");
  } else if (failure !== null) {
    // 那一行已经看不到了。
    reportFailure(failure, host);
  } else {
    Haptics.notification("error");
    toast.show({ tone: "error", text: onHost(host, t("appRssNotCreated")) });
  }
}

/** 选中的条目里有下载过的，先问要不要重新下载；返回要下载的，取消时为 `null`。 */
export async function chooseDownloads(items: readonly RssItemDto[]): Promise<readonly RssItemDto[] | null> {
  const again = items.filter(wasDownloaded).length;
  if (again === 0) return items;
  const fresh = items.length - again;
  const choice = await confirm<"fresh" | "all">({
    title: fresh > 0 ? t("appRssAgainTitle", { n: again }) : t("appRssAgainOnlyTitle", { n: again }),
    message: t("appRssAgainMessage"),
    actions:
      fresh > 0
        ? [
            { id: "fresh", label: t("appRssAgainFresh", { n: fresh }) },
            { id: "all", label: t("appRssAgainAll", { n: again }) },
          ]
        : [{ id: "all", label: t("rssActionRedownload") }],
  });
  if (choice === null) return null;
  // 确认期间主机可能已自动下载了其中几条。
  return choice === "all" ? items : untracked(() => items.filter((item) => !wasDownloaded(findItem(item.sourceId, item.guid) ?? item)));
}

export async function copyText(text: string): Promise<void> {
  try {
    await native.clipboard.write({ text });
    toast.show({ text: t("mobileRssCopied") });
  } catch (error) {
    reportFailure(error);
  }
}

/** 返回 PNG 的 data URL。 */
export async function loadImage(host: PageHost, item: RssItemDto, index: number): Promise<string> {
  const { pngBase64 } = await host.rpc.call<{ pngBase64: string }>(METHOD.DAEMON_RSS_GET_IMAGE, {
    sourceId: item.sourceId,
    guid: item.guid,
    index,
  });
  return `data:image/png;base64,${pngBase64}`;
}

// —— 订阅源 ——

/** 主机抓取一个源最多等 30 秒。 */
const REFRESH_MS = 45_000;

/** 请求更新时的 `lastFetchAt`；它变了就是有了结果。 */
const refreshes = signal<ReadonlyMap<string, number>>(new Map());
const refreshKey = (hostId: string, sourceId: string) => `${hostId}:${sourceId}`;

export function isRefreshing(source: RssSourceDto): boolean {
  if (session.readonly()) return false;
  // 新建或改过地址的源，主机随即抓取。
  if (source.lastFetchAt === 0 && source.lastError === "" && source.enabled) return true;
  return refreshes().get(refreshKey(session.hostId(), source.sourceId)) === source.lastFetchAt;
}

/** 更新的结果（条目、失败原因）随快照出现，这里只报告没能发起的。 */
export async function refreshSources(host: PageHost, sources: readonly RssSourceDto[]): Promise<void> {
  let failure: unknown = null;
  await Promise.all(
    sources.map(async ({ sourceId, lastFetchAt }) => {
      const key = refreshKey(host.hostId, sourceId);
      const forget = () => {
        if (untracked(refreshes).get(key) === lastFetchAt) refreshes.update((all) => withEntry(all, key, undefined));
      };
      refreshes.update((all) => withEntry(all, key, lastFetchAt));
      try {
        await host.rpc.daemon.rss.refreshSource({ sourceId });
        setTimeout(forget, REFRESH_MS);
      } catch (error) {
        failure ??= error;
        forget();
      }
    }),
  );
  if (failure !== null) reportFailure(failure, host);
}

/** 返回是否已删除。 */
export async function deleteSource(host: PageHost, source: RssSourceDto): Promise<boolean> {
  const choice = await confirm({
    title: t("appRssDeleteTitle", { name: sourceDisplayName(source), host: untracked(() => host.name()) }),
    message: t("appRssDeleteMessage"),
    actions: [{ id: "delete", label: t("rssDeleteSource"), destructive: true }],
  });
  if (choice === null) return false;
  try {
    await host.rpc.daemon.rss.deleteSource({ sourceId: source.sourceId });
    return true;
  } catch (error) {
    reportFailure(error, host);
    return false;
  }
}

/** 全部新条目改为已忽略；主机不再自动下载它们。以协议错误拒绝。 */
async function ignoreAll(host: PageHost, sourceId: string): Promise<void> {
  await host.rpc.daemon.rss.itemAction({ sourceId, action: "readAll" });
}

export async function ignoreAllNew(host: PageHost, source: RssSourceDto): Promise<void> {
  const choice = await confirm({
    title: t("appRssIgnoreAllTitle", { name: sourceDisplayName(source), n: source.unreadCount }),
    message: t("appRssIgnoreAllMessage"),
    actions: [{ id: "ignore", label: t("rssActionIgnore"), destructive: true }],
  });
  if (choice === null) return;
  try {
    await ignoreAll(host, source.sourceId);
  } catch (error) {
    reportFailure(error, host);
  }
}

/** 打开自动下载后，主机会把积下的新条目也下载掉；有积压时先问清楚。返回是否继续打开。 */
export async function settleBacklog(host: PageHost, source: RssSourceDto): Promise<boolean> {
  if (source.unreadCount === 0) return true;
  const choice = await confirm({
    title: t("appRssBacklogTitle", { n: source.unreadCount }),
    message: t("appRssBacklogMessage"),
    actions: [
      { id: "future", label: t("appRssBacklogFuture") },
      { id: "all", label: t("appRssBacklogAll", { n: source.unreadCount }) },
    ],
  });
  if (choice !== "future") return choice === "all";
  try {
    await ignoreAll(host, source.sourceId);
    return true;
  } catch (error) {
    reportFailure(error, host);
    return false;
  }
}

/** 保存新的排列；返回是否成功，失败时已说明。 */
export async function reorderSources(host: PageHost, sourceIds: readonly string[]): Promise<boolean> {
  try {
    await host.rpc.call(METHOD.DAEMON_RSS_REORDER_SOURCES, { sourceIds });
    return true;
  } catch (error) {
    reportFailure(error, host, t("rssReorderSourcesFailed"));
    return false;
  }
}
