// 一个会话的快照投影：把 `wire` 批归约成快照。一批只引起一次响应式更新，
// 单个任务的变化只更新读这个任务的地方。
import { batch, signal } from "nsh";
import type { WireError, WireItem } from "../bridge";
import { BridgeError } from "../bridge";
import type { DownloadTaskView } from "../shared/downloads";
import { buildLocalView } from "../shared/downloads";
import type {
  AgentEvent,
  AgentSnapshot,
  DaemonEvent,
  DaemonSnapshot,
  ErrorReason,
  QueuePositionDto,
  ServiceHello,
  TaskActivityDto,
  TaskDto,
  TaskRuntimeDto,
} from "../shared/protocol";
import { applyAgentEvents, normalizeAgentEvent, tablesLoading, taskById, touchedTaskIds } from "../shared/reducer";
import { KeyedSignal } from "./keyedSignal";
import { QueueIndex } from "./queueIndex";
import { reuseFields, reuseItems } from "./sameData";
import { TableReload } from "./tableReload";
import { TaskJournal } from "./taskJournal";
import { Transfers } from "./transfers";
import { Verdicts } from "./verdict";

/**
 * - `connecting`：还没有任何数据；
 * - `syncing`：已连上，任务表还在分页载入；
 * - `ready`：数据完整且实时；
 * - `stale`：断开或下载服务不在线，数据是最后一份；
 * - `failed`：会话已结束，要重新打开。
 */
export type SessionPhase = "connecting" | "syncing" | "ready" | "stale" | "failed";

export interface SessionRevoked {
  seq: number;
  reason: ErrorReason;
}

const NONE: ReadonlySet<string> = new Set();

/** 不进快照的插件事件；`resync`：换过快照，期间的视图帧可能丢了。 */
export type PluginEvent =
  | Extract<DaemonEvent, { type: "pluginViewFrame" | "pluginViewClosed" | "pluginToast" }>
  | { type: "resync" };

export class Projection {
  readonly phase = signal<SessionPhase>("connecting");
  /** 会话结束的原因；仅 `failed`。 */
  readonly error = signal<BridgeError | null>(null);
  readonly hello = signal<ServiceHello | null>(null);
  /** 登录被撤销的原因，每来一次 `seq` 加 1。 */
  readonly revoked = signal<SessionRevoked | null>(null);
  /** 整份快照；每批都会更新。只用到个别字段时用 `agentField` / `daemonField`。 */
  readonly snapshot = signal<AgentSnapshot | null>(null);
  readonly transfers = new Transfers();
  readonly queues = new QueueIndex();
  readonly journal = new TaskJournal();
  /** 任务表每并入一次重新同步的内容加一：那些变化发生在断线期间，不是刚刚发生的。 */
  readonly resyncs = signal(0);

  private state: AgentSnapshot | null = null;
  /** 没有断线。 */
  private live = false;
  /** 数据是实时的：`syncing` 或 `ready`。 */
  private connected = false;
  /** 正在接收的新表；收满之前界面沿用旧表。 */
  private reload: TableReload | null = null;
  private readonly tables: boolean;
  private readonly pluginListeners = new Set<(event: PluginEvent) => void>();
  /** 审查票据必须看到每一帧，不能只观察合批后的最终状态（A→B→A）。 */
  private readonly diagnosticListeners = new Set<(event: AgentEvent | null) => void>();

  private readonly agentFields = new KeyedSignal<keyof AgentSnapshot, unknown>((key) => this.state?.[key]);
  private readonly daemonFields = new KeyedSignal<keyof DaemonSnapshot, unknown>((key) => this.state?.daemon[key]);
  private readonly tasks = new KeyedSignal<string, TaskDto | undefined>((id) => this.peekTask(id));
  private readonly runtimes = new KeyedSignal<string, TaskRuntimeDto | undefined>(
    (id) => this.state?.daemon.taskRuntime[id],
  );
  private readonly views = new KeyedSignal<string, DownloadTaskView | undefined>((id) => this.buildView(id));
  private readonly groups = new KeyedSignal<string, readonly string[]>((id) => this.scanGroup(id), sameIds);

  /** `tables` 为假时不载入分页的任务表；只发命令、不显示任务的会话用。 */
  constructor(tables: boolean) {
    this.tables = tables;
  }

  /** 此刻的快照，不建立依赖。 */
  get current(): AgentSnapshot | null {
    return this.state;
  }

  /** 此刻的任务，不建立依赖。 */
  peekTask(taskId: string): TaskDto | undefined {
    return this.state === null ? undefined : taskById(this.state.daemon.tasks, taskId);
  }

  /** 不能发命令：数据不是实时的。 */
  readonly(): boolean {
    const phase = this.phase();
    return phase !== "ready" && phase !== "syncing";
  }

  /** 快照里的一个字段；只在这个字段变化时更新。 */
  agentField<K extends keyof AgentSnapshot>(key: K): AgentSnapshot[K] | undefined {
    return this.agentFields.read(key) as AgentSnapshot[K] | undefined;
  }

  daemonField<K extends keyof DaemonSnapshot>(key: K): DaemonSnapshot[K] | undefined {
    return this.daemonFields.read(key) as DaemonSnapshot[K] | undefined;
  }

  task(taskId: string): TaskDto | undefined {
    return this.tasks.read(taskId);
  }

  taskRuntime(taskId: string): TaskRuntimeDto | undefined {
    return this.runtimes.read(taskId);
  }

  /** 任务的展示视图，含实时速度与剩余时间；`src/shared` 的文案与判定函数都用它。 */
  taskView(taskId: string): DownloadTaskView | undefined {
    return this.views.read(taskId);
  }

  /** 任务组的成员 id，按任务表的顺序；只在成员增减时更新。 */
  groupTaskIds(groupId: string): readonly string[] {
    return this.groups.read(groupId);
  }

  apply(items: readonly WireItem[]): void {
    batch(() => {
      const before = this.state;
      let events: AgentEvent[] = [];
      let verdicts = this.verdicts();
      let resynced = false;
      for (const item of items) {
        switch (item.t) {
          case "snapshot":
            // 快照已包含它之前的全部事件。
            events = [];
            resynced = true;
            this.live = true;
            this.hello.set(item.hello);
            this.transfers.clearSamples();
            this.begin(item.snapshot);
            verdicts = this.verdicts();
            break;
          case "page":
            if (this.tables) this.receive(item.tasks, item.queuePositions);
            break;
          case "event":
            events.push(verdicts.judge(normalizeAgentEvent(item.event)));
            break;
          case "stale":
            this.live = false;
            break;
          case "fatal":
            this.live = false;
            this.error.set(fatalError(item.error));
            break;
        }
      }
      this.publish(before, this.reduce(events), resynced);
      this.journal.deliver(this.journalOf(events), resynced);
      this.deliverPluginEvents(events, resynced);
      if (this.diagnosticListeners.size > 0) {
        for (const listener of [...this.diagnosticListeners]) {
          if (resynced) listener(null);
          for (const event of events) listener(event);
        }
      }
    });
  }

  /** 每条归一化后的代理事件（整份快照替换为 null），供下载诊断撤销旧审查。 */
  onDiagnosticEvent(listener: (event: AgentEvent | null) => void): () => void {
    this.diagnosticListeners.add(listener);
    return () => this.diagnosticListeners.delete(listener);
  }

  /** 插件界面的帧、会话结束与提示，按到达顺序；返回停止函数。 */
  onPluginEvent(listener: (event: PluginEvent) => void): () => void {
    this.pluginListeners.add(listener);
    return () => {
      this.pluginListeners.delete(listener);
    };
  }

  private deliverPluginEvents(events: readonly AgentEvent[], resynced: boolean): void {
    if (this.pluginListeners.size === 0) return;
    const emit = (event: PluginEvent): void => {
      for (const listener of [...this.pluginListeners]) listener(event);
    };
    if (resynced) emit({ type: "resync" });
    for (const event of events) {
      if (event.type === "daemonSnapshotReplaced") emit({ type: "resync" });
      else if (event.type === "daemon") {
        const change = event.data;
        if (change.type === "pluginViewFrame" || change.type === "pluginViewClosed" || change.type === "pluginToast") emit(change);
      }
    }
  }

  /** 会话结束；数据保留。已有原因时不覆盖。 */
  end(error: BridgeError): void {
    batch(() => {
      this.live = false;
      this.reload = null;
      if (this.error() === null) this.error.set(error);
      this.publish(this.state, NONE);
    });
  }

  /** 重新打开会话之前调用：旧数据留着，等新快照替换。 */
  restart(): void {
    batch(() => {
      this.live = false;
      this.error.set(null);
      this.publish(this.state, NONE);
    });
  }

  private verdicts(): Verdicts {
    return new Verdicts((taskId) => this.peekTask(taskId), this.state?.daemon.runtimeStats.retryPendingTasks ?? 0);
  }

  private scanGroup(groupId: string): readonly string[] {
    const ids: string[] = [];
    for (const task of this.state?.daemon.tasks ?? []) if (task.groupId === groupId) ids.push(task.taskId);
    return ids;
  }

  private buildView(taskId: string): DownloadTaskView | undefined {
    const task = this.peekTask(taskId);
    if (this.state === null || task === undefined) return undefined;
    const speed = this.transfers.speedOf(taskId);
    return buildLocalView(
      task,
      speed?.download ?? null,
      this.state.daemon.priority[0] === taskId,
      null,
      this.state.daemon.taskRuntime[taskId],
      this.connected,
      speed?.upload ?? null,
    );
  }

  /** 换上新快照。直接带在快照里的表当作唯一的一页，与分页到达的一样并入旧表。 */
  private begin(snapshot: AgentSnapshot): void {
    const { tasks, queuePositions } = snapshot.daemon;
    const { taskTotal = tasks.length, queueTotal = queuePositions.length } = snapshot.daemon;
    const daemon = { ...snapshot.daemon, tasks: [], queuePositions: [], taskTotal, queueTotal };
    this.state = this.keep({ ...snapshot, daemon });
    this.reload = new TableReload(taskTotal, queueTotal);
    this.receive(tasks, queuePositions);
  }

  private receive(tasks: readonly TaskDto[], queuePositions: readonly QueuePositionDto[]): void {
    const { reload, state } = this;
    if (reload === null || state === null) return;
    const daemon = reload.add(state.daemon, tasks, queuePositions);
    if (reload.complete) this.reload = null;
    if (daemon === state.daemon) return;
    this.state = { ...state, daemon };
    this.resyncs.update((count) => count + 1);
  }

  /** 内容没变的沿用旧对象，读它们的地方不更新。表还没给全时沿用旧表，列表不清空。 */
  private keep(next: AgentSnapshot): AgentSnapshot {
    const previous = this.state;
    if (previous === null) return next;
    if (next.remoteTasks !== previous.remoteTasks) {
      // 其中一个任务有进展，主机就推来整份名单。
      next = { ...next, remoteTasks: reuseItems(previous.remoteTasks, next.remoteTasks, ({ id }) => id) };
    }
    const { daemon } = next;
    if (!tablesLoading(daemon)) return next;
    const tasks = daemon.taskTotal !== undefined && daemon.tasks.length === 0 ? previous.daemon.tasks : daemon.tasks;
    const queuePositions =
      daemon.queueTotal !== undefined && daemon.queuePositions.length === 0
        ? previous.daemon.queuePositions
        : daemon.queuePositions;
    const kept = reuseFields(previous.daemon, { ...daemon, tasks, queuePositions });
    return reuseFields(previous, { ...next, daemon: kept });
  }

  /** 应用一批事件，返回传输采样变过的任务。 */
  private reduce(events: readonly AgentEvent[]): ReadonlySet<string> {
    if (this.state === null || events.length === 0) return NONE;
    this.state = this.keep(applyAgentEvents(this.state, events));
    const sampled = new Set<string>();
    for (const event of events) {
      if (event.type === "sessionRevoked") {
        const reason = event.data;
        this.revoked.update((last) => ({ seq: (last?.seq ?? 0) + 1, reason }));
      }
      if (event.type !== "daemon") continue;
      const change = event.data;
      if (change.type === "taskRuntimeChanged") {
        sampled.add(change.data.taskId);
      } else if (change.type === "engine" && change.data.type === "taskProgress") {
        this.transfers.sample(change.data);
        sampled.add(change.data.taskId);
      } else if (change.type === "engine" && change.data.type === "segmentProgress") {
        // 分段会单独到达：主机重启后补发暂停任务的分段，不带新的进度。
        sampled.add(change.data.taskId);
      }
    }
    return sampled;
  }

  private journalOf(events: readonly AgentEvent[]): ReadonlyMap<string, TaskActivityDto[]> {
    const entries = new Map<string, TaskActivityDto[]>();
    for (const event of events) {
      if (event.type !== "daemon" || event.data.type !== "taskActivityAdded") continue;
      const entry = event.data.data;
      if (!this.journal.wants(entry.taskId)) continue;
      const added = entries.get(entry.taskId);
      if (added === undefined) entries.set(entry.taskId, [entry]);
      else added.push(entry);
    }
    return entries;
  }

  /** `resynced`：换上了新快照，每个任务的传输采样都可能变过。 */
  private publish(before: AgentSnapshot | null, sampled: ReadonlySet<string>, resynced = false): void {
    const phase = this.phaseNow();
    const connected = phase === "ready" || phase === "syncing";
    const reconnected = connected !== this.connected;
    this.connected = connected;
    this.phase.set(phase);

    const state = this.state;
    if (state === null) return;
    const touched = touchedBetween(before, state);
    const changed = touched === null || resynced ? null : new Set([...touched, ...sampled]);
    if (state !== before || sampled.size > 0) {
      this.transfers.update(state.daemon, touched);
      this.queues.update(state.daemon.tasks, touched);
      this.snapshot.set(state);
      this.agentFields.refresh(null);
      this.daemonFields.refresh(null);
      this.tasks.refresh(touched);
      this.groups.refresh(touched === null ? null : regrouped(before, state, touched));
      this.runtimes.refresh(changed);
    }
    // 视图里带着「数据是否实时」与「是否优先」，这两项变化时全部重建。
    const rebuilt = reconnected || before?.daemon.priority !== state.daemon.priority;
    this.views.refresh(rebuilt ? null : changed);
  }

  private phaseNow(): SessionPhase {
    if (this.error() !== null) return "failed";
    if (this.state === null) return "connecting";
    if (!this.live || !this.state.daemonConnected) return "stale";
    return this.tables && tablesLoading(this.state.daemon) ? "syncing" : "ready";
  }
}

/** 两份快照之间变过的任务；`null` = 整表换过。 */
function touchedBetween(before: AgentSnapshot | null, after: AgentSnapshot): ReadonlySet<string> | null {
  if (before === null) return null;
  if (before.daemon.tasks === after.daemon.tasks) return NONE;
  return touchedTaskIds(before.daemon.tasks, after.daemon.tasks);
}

/** 成员有增减的任务组。 */
function regrouped(before: AgentSnapshot | null, after: AgentSnapshot, touched: ReadonlySet<string>): Set<string> {
  const groups = new Set<string>();
  for (const id of touched) {
    const left = before === null ? undefined : taskById(before.daemon.tasks, id)?.groupId;
    const right = taskById(after.daemon.tasks, id)?.groupId;
    if (left === right) continue;
    if (left) groups.add(left);
    if (right) groups.add(right);
  }
  return groups;
}

const sameIds = (left: readonly string[], right: readonly string[]): boolean =>
  left.length === right.length && left.every((id, index) => id === right[index]);

function fatalError(error: WireError): BridgeError {
  return new BridgeError(error.code, error.message, { reason: error.reason, retryable: error.retryable ?? false });
}
