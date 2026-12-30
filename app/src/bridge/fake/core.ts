// 一台假主机：内存里的 agent 与 daemon。事件先过共享归约器再下发，快照与事件因此总是一致。
import type {
  AgentEvent,
  AgentSnapshot,
  DaemonConfigPatch,
  DaemonEvent,
  JsonValue,
  PreferencesPatchParams,
  ServiceHello,
  TaskActivityPage,
  TaskDto,
  TaskSpeedHistoryQuery,
} from "../../shared/protocol";
import { METHOD, SEEDING_STATUS, TASK_STATUS } from "../../shared/protocol";
import { applyAgentEvents } from "../../shared/reducer";
import { BridgeError } from "../error";
import type { ImportUpdate, WireError, WireItem } from "../types";
import { sampleBtFiles, sampleBtStatus } from "./btSamples";
import { installCreating, PROBED_SIZE } from "./creating";
import { sampleRssItems } from "./rssSamples";
import { MIB, sampleHello, sampleRuntime, sampleSnapshot, sampleSpeedHistory } from "./samples";
import type { SampleOptions } from "./samples";

/** 没有单独指定时，每个传输中的任务每秒前进这么多。 */
const DEFAULT_SPEED = 4 * MIB;
const SEED_SPEED = 400 * 1024;
/** 任务表每页的行数，与 `native/mobile/src/wire.rs` 相同；不超过一页的表直接放在快照里。 */
const TASK_PAGE = 512;

type Progress = Extract<Extract<DaemonEvent, { type: "engine" }>["data"], { type: "taskProgress" }>;
type Responder = (params: unknown) => unknown;

const OK = { ok: true };
const NO_ACTIVITY: TaskActivityPage = { entries: [], hasMore: false, oldestId: null, newestId: null, truncated: false };

export class FakeCore {
  readonly hostId: string;
  readonly hello: ServiceHello;
  /** 每个任务的下载速度（B/s），可在测试里改。 */
  readonly speeds = new Map<string, number>([
    ["t-iso", 8.2 * MIB],
    ["t-stream", 1.6 * MIB],
  ]);

  private state: AgentSnapshot;
  private clock: number;
  private sequence = 1;
  /** 界面还没确认的批量导入。 */
  private readonly imports = new Map<string, ImportUpdate>();
  private readonly listeners = new Set<(items: WireItem[]) => void>();
  private readonly responders = new Map<string, Responder>();

  constructor(hostId: string, options: SampleOptions) {
    this.hostId = hostId;
    this.hello = sampleHello(`fake-${hostId}`);
    this.state = sampleSnapshot(options);
    this.clock = options.now;
    this.installTaskMethods();
    this.installConfigMethods(options.now);
    installCreating(this);
  }

  get snapshot(): AgentSnapshot {
    return this.state;
  }

  /** 主机的时间（毫秒），随 `advance` 前进。 */
  get now(): number {
    return this.clock;
  }

  /** 换掉整份快照并下发（对应重连、重同步）。 */
  replace(snapshot: AgentSnapshot): void {
    this.state = snapshot;
    this.sendSnapshot();
  }

  /** 新接入的流先收到的各批：还没确认的导入，然后是快照与任务表的各页。 */
  attachBatches(): WireItem[][] {
    const imports = [...this.imports].map(([importId, update]): WireItem => ({ t: "import", importId, update }));
    return imports.length === 0 ? this.snapshotBatches() : [imports, ...this.snapshotBatches()];
  }

  private snapshotBatches(): WireItem[][] {
    const { hello, state } = this;
    const { tasks } = state.daemon;
    if (tasks.length <= TASK_PAGE) return [[{ t: "snapshot", hello, snapshot: state }]];
    const daemon = { ...state.daemon, tasks: [], taskTotal: tasks.length };
    const batches: WireItem[][] = [[{ t: "snapshot", hello, snapshot: { ...state, daemon } }]];
    for (let at = 0; at < tasks.length; at += TASK_PAGE) {
      batches.push([{ t: "page", tasks: tasks.slice(at, at + TASK_PAGE), queuePositions: [] }]);
    }
    return batches;
  }

  private sendSnapshot(): void {
    for (const batch of this.snapshotBatches()) this.send(batch);
  }

  subscribe(listener: (items: WireItem[]) => void): () => void {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  /** 原样下发一批元素，不改快照。 */
  send(items: WireItem[]): void {
    for (const listener of [...this.listeners]) listener(items);
  }

  push(...events: AgentEvent[]): void {
    this.state = applyAgentEvents(this.state, events);
    this.send(events.map((event) => ({ t: "event", event })));
  }

  daemon(...events: DaemonEvent[]): void {
    this.push(...events.map((data): AgentEvent => ({ type: "daemon", data })));
  }

  disconnect(): void {
    this.send([{ t: "stale" }]);
  }

  reconnect(): void {
    this.sendSnapshot();
  }

  /** 下发一次导入的进度或结果；确认之前新接入的流会再收到。 */
  updateImport(importId: string, update: ImportUpdate): void {
    this.imports.set(importId, update);
    this.send([{ t: "import", importId, update }]);
  }

  /** 还没有结果的导入不受影响。 */
  acknowledgeImport(importId: string): void {
    if (this.imports.get(importId)?.kind === "finished") this.imports.delete(importId);
  }

  /** 会话不可恢复地结束；导入属于会话，新开的会话里没有它们。 */
  crash(error: WireError): void {
    this.imports.clear();
    this.send([{ t: "fatal", error }]);
  }

  /** 新增或替换一个协议方法的应答；抛 `BridgeError` 即失败。 */
  respond(method: string, responder: Responder): void {
    this.responders.set(method, responder);
  }

  invoke(method: string, params: unknown): unknown {
    const responder = this.responders.get(method);
    if (responder === undefined) throw new BridgeError("unsupported", `fake host has no ${method}`);
    return responder(params);
  }

  task(taskId: string): TaskDto {
    const task = this.state.daemon.tasks.find((item) => item.taskId === taskId);
    if (task === undefined) throw new BridgeError("notFound", `task ${taskId} not found`);
    return task;
  }

  /** 开始提供详情里的速度记录与做种样例，只给演示用：曲线会一直滚动，测试等不到画面静止；种子的应答由各测试自己给。 */
  serveDetails(): void {
    this.respond(METHOD.DAEMON_TASK_BT_FILES, () => sampleBtFiles());
    this.respond(METHOD.DAEMON_TASK_BT_STATUS, () => sampleBtStatus(Date.now()));
    this.respond(METHOD.DAEMON_TASK_SPEED_HISTORY, (params) => {
      const { taskId } = params as TaskSpeedHistoryQuery;
      return sampleSpeedHistory(this.task(taskId), this.speeds.get(taskId) ?? DEFAULT_SPEED);
    });
  }

  /** 传输前进 `ms` 毫秒：进度与采样一批下发，走满的任务转为已完成。 */
  advance(ms: number): void {
    this.clock += ms;
    this.sequence += 1;
    const events: DaemonEvent[] = [];
    let download = 0;
    let upload = 0;
    let active = 0;
    for (const task of this.state.daemon.tasks) {
      if (task.status === TASK_STATUS.preparing) {
        events.push({
          type: "taskChanged",
          data: { ...task, status: TASK_STATUS.downloading, totalBytes: PROBED_SIZE },
        });
      } else if (task.status === TASK_STATUS.downloading) {
        const speed = this.speeds.get(task.taskId) ?? DEFAULT_SPEED;
        const next = task.downloadedBytes + Math.round((speed * ms) / 1000);
        if (task.totalBytes > 0 && next >= task.totalBytes) {
          events.push({
            type: "taskChanged",
            data: {
              ...task,
              status: TASK_STATUS.completed,
              downloadedBytes: task.totalBytes,
              completedAt: String(Math.floor(this.clock / 1000)),
            },
          });
          continue;
        }
        active += 1;
        download += speed;
        events.push(
          this.progress(task.taskId, { downloadedBytes: next, speed }),
          { type: "taskRuntimeChanged", data: sampleRuntime(task.taskId, next, task.totalBytes, this.clock, this.sequence) },
        );
      } else if (task.seedingStatus === SEEDING_STATUS.seeding) {
        upload += SEED_SPEED;
        events.push(this.progress(task.taskId, { uploadSpeed: SEED_SPEED }));
      }
    }
    events.push({
      type: "runtimeStatsChanged",
      data: {
        ...this.state.daemon.runtimeStats,
        activeTasks: active,
        totalDownloadBps: download,
        totalUploadBps: upload,
      },
    });
    this.daemon(...events);
  }

  /** 一帧进度；没写的字段沿用任务现在的值。 */
  progress(taskId: string, patch: Partial<Progress>): DaemonEvent {
    const task = this.task(taskId);
    return {
      type: "engine",
      data: {
        type: "taskProgress",
        taskId,
        status: task.status,
        downloadedBytes: task.downloadedBytes,
        totalBytes: task.totalBytes,
        speed: 0,
        uploadSpeed: 0,
        fileName: task.fileName,
        saveDir: task.saveDir,
        url: task.url,
        errorMessage: "",
        uploadedBytes: task.uploadedBytes,
        seedingStatus: task.seedingStatus,
        seedingMessage: "",
        seedingTimeSecs: task.seedingTimeSecs,
        ...patch,
      },
    };
  }

  private change(taskIds: readonly string[], patch: (task: TaskDto) => Partial<TaskDto>): void {
    const data = taskIds.map((taskId) => {
      const task = this.task(taskId);
      return { ...task, ...patch(task) };
    });
    if (data.length > 0) this.daemon({ type: "tasksChanged", data });
  }

  private installTaskMethods(): void {
    const ids = (params: unknown): string[] => {
      const { taskId, taskIds } = params as { taskId?: string; taskIds?: string[] };
      return taskIds ?? (taskId === undefined ? [] : [taskId]);
    };
    const pause: Responder = (params) => {
      this.change(ids(params), () => ({ status: TASK_STATUS.paused, errorMessage: "" }));
      return OK;
    };
    const resume: Responder = (params) => {
      this.change(ids(params), (task) => ({
        status: task.totalBytes > 0 ? TASK_STATUS.downloading : TASK_STATUS.preparing,
        errorMessage: "",
      }));
      return OK;
    };
    const remove: Responder = (params) => {
      this.daemon({ type: "tasksDeleted", data: { taskIds: ids(params) } });
      return OK;
    };
    const withStatus = (...wanted: number[]): { taskIds: string[] } => ({
      taskIds: this.state.daemon.tasks.filter((task) => wanted.includes(task.status)).map((task) => task.taskId),
    });
    this.respond(METHOD.DAEMON_TASK_PAUSE, pause);
    this.respond(METHOD.DAEMON_TASK_PAUSE_MANY, pause);
    this.respond(METHOD.DAEMON_TASK_PAUSE_ALL, () => pause(withStatus(TASK_STATUS.downloading, TASK_STATUS.preparing)));
    this.respond(METHOD.DAEMON_TASK_RESUME, resume);
    this.respond(METHOD.DAEMON_TASK_RESUME_MANY, resume);
    this.respond(METHOD.DAEMON_TASK_RESUME_ALL, () => resume(withStatus(TASK_STATUS.paused)));
    this.respond(METHOD.DAEMON_TASK_DELETE, remove);
    this.respond(METHOD.DAEMON_TASK_DELETE_MANY, remove);
    this.respond(METHOD.DAEMON_TASK_RESCAN, () => OK);
    this.respond(METHOD.DAEMON_TASK_GET, (params) => this.task((params as { taskId: string }).taskId));
    this.respond(METHOD.DAEMON_TASK_RENAME, (params) => {
      const { taskId, fileName } = params as { taskId: string; fileName: string };
      this.change([taskId], () => ({ fileName }));
      return OK;
    });
    this.respond(METHOD.DAEMON_TASK_ACTIVITY, () => NO_ACTIVITY);
    this.respond(METHOD.DAEMON_SELECTION_RESOLVE, (params) => {
      this.daemon({ type: "selectionResolved", data: { requestId: (params as { requestId: string }).requestId } });
      return OK;
    });
  }

  private installConfigMethods(now: number): void {
    this.respond(METHOD.DAEMON_CONFIG_GET, () => this.state.daemon.config);
    this.respond(METHOD.DAEMON_CONFIG_PATCH, (params) => {
      const { expectedRevision, values } = params as DaemonConfigPatch;
      const { config } = this.state.daemon;
      if (expectedRevision !== config.revision) {
        throw new BridgeError("conflict", "config revision conflict", { retryable: true, revision: config.revision });
      }
      const next = { revision: config.revision + 1, values: { ...config.values, ...values } };
      this.daemon({ type: "configChanged", data: next });
      return next;
    });
    this.respond(METHOD.AGENT_PREFERENCES_PATCH, (params) => {
      const { values } = params as PreferencesPatchParams;
      const revision = this.state.preferences.revision + 1;
      const merged: Record<string, JsonValue> = { ...this.state.preferences.values, ...values };
      this.push({ type: "preferencesChanged", data: { revision, values: merged } });
      return { ok: true, revision };
    });
    this.respond(METHOD.DAEMON_RSS_LIST_SOURCES, () => this.state.daemon.rssSources);
    this.respond(METHOD.DAEMON_RSS_GET_ITEMS, (params) =>
      sampleRssItems((params as { sourceId: string }).sourceId, now),
    );
  }
}
