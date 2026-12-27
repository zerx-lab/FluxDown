// 假主机上的新建与编辑：单条、成批、预检、批量导入、下发到别的设备。
import type {
  CreateTaskRequest,
  DaemonCreateTasksParams,
  DaemonCreateTasksResult,
  DaemonPreflightCreateParams,
  DaemonPreflightCreateResult,
  EditTaskParams,
  LinkDispatchResult,
  LinkProbeResult,
  RemoteDispatchParams,
  RemoteDispatchResult,
  RemoteTaskDto,
  TaskDto,
  TaskEditSnapshot,
  TaskRedownloadInfo,
} from "../../shared/protocol";
import { METHOD, TASK_STATUS } from "../../shared/protocol";
import { BridgeError } from "../error";
import type { ImportSummary } from "../types";
import type { FakeCore } from "./core";
import { MIB, sampleTask } from "./samples";

/** 「准备中」的任务探测完成后得到的大小。 */
export const PROBED_SIZE = 240 * MIB;

interface ImportStart {
  batches: { common: CreateTaskRequest; items: { url: string; fileName?: string }[] }[];
}

const OK = { ok: true };

const nameIn = (url: string): string => decodeURIComponent(url.split(/[?#]/, 1)[0]?.split("/").pop() ?? "");

/** 去掉没有给出的字段，免得盖掉原值。 */
const given = <T extends object>(fields: T): { [K in keyof T]?: Exclude<T[K], undefined> } =>
  Object.fromEntries(Object.entries(fields).filter(([, value]) => value !== undefined)) as {
    [K in keyof T]?: Exclude<T[K], undefined>;
  };

/** 请求头、Cookie 与线程数不在 `TaskDto` 里，假主机收下但不保留。 */
function editSnapshot({ taskId, url, saveDir, fileName, proxyUrl, status, properties }: TaskDto): TaskEditSnapshot {
  const open = status !== TASK_STATUS.completed;
  return {
    taskId,
    url,
    saveDir,
    fileName,
    proxyUrl,
    revision: JSON.stringify([saveDir, fileName, proxyUrl, properties]),
    segments: 0,
    properties: {
      downloadLimitBps: 0,
      userAgent: "",
      authRef: "",
      category: "",
      tags: [],
      scheduledAt: 0,
      ...properties,
    },
    headers: {},
    cookiesConfigured: false,
    capabilities: { request: open, proxy: open, storage: true, rename: true, segments: open, schedule: open },
  };
}

export function installCreating(core: FakeCore): void {
  let made = 0;
  const nextId = (prefix: string): string => {
    made += 1;
    return `${prefix}-${made}`;
  };

  /** 一次提交的任务同时出现。 */
  const create = (requests: readonly CreateTaskRequest[]): string[] => {
    const tasks = requests.map((request) => {
      const taskId = nextId("t-new");
      return sampleTask({
        taskId,
        url: request.url,
        fileName: request.fileName || nameIn(request.url) || taskId,
        saveDir: request.saveDir || core.snapshot.daemon.runtimeStats.saveDir,
        queueId: request.queueId ?? "",
        status: request.startPaused ? TASK_STATUS.paused : TASK_STATUS.preparing,
        createdAt: String(Math.floor(core.now / 1000)),
      });
    });
    core.daemon({ type: "tasksChanged", data: tasks });
    return tasks.map(({ taskId }) => taskId);
  };
  const createOne = (params: unknown): { taskId: string } => {
    const [taskId] = create([(params as { request: CreateTaskRequest }).request]);
    return { taskId };
  };

  core.respond(METHOD.DAEMON_TASK_CREATE, createOne);
  core.respond("session.redownloadTask", createOne);
  core.respond("session.categorySaveDir", () => null);

  /** 同一个 `batchId` 再来时返回首次的结果，不重复新建。 */
  const batches = new Map<string, DaemonCreateTasksResult>();
  core.respond(METHOD.DAEMON_TASK_CREATE_MANY, (params) => {
    const { batchId, common, items } = params as DaemonCreateTasksParams;
    let result = batches.get(batchId);
    if (result === undefined) {
      const ids = create(items.map(({ url, fileName, nameHint }) => ({ ...common, url, fileName: fileName || nameHint || "" })));
      result = { results: ids.map((taskId) => ({ taskId })) };
      batches.set(batchId, result);
    }
    return result;
  });

  core.respond(METHOD.DAEMON_TASK_LIST, (params) => {
    const { cursor = "", limit = Infinity } = (params ?? {}) as { cursor?: string; limit?: number };
    const tasks = core.snapshot.daemon.tasks.filter((task) => task.taskId > cursor);
    // 与真实主机的原始回执一样，省略空的 `originUrl`。
    return tasks
      .sort((a, b) => (a.taskId < b.taskId ? -1 : 1))
      .slice(0, limit)
      .map(({ originUrl, ...task }) => (originUrl === "" ? task : { ...task, originUrl }));
  });

  core.respond(METHOD.DAEMON_TASK_PREFLIGHT_CREATE, (params): DaemonPreflightCreateResult => {
    const { url } = params as DaemonPreflightCreateParams;
    const { tasks } = core.snapshot.daemon;
    return {
      activeDuplicate: tasks.some((task) => task.url === url && task.status !== TASK_STATUS.completed),
      fileConflict: false,
    };
  });

  core.respond(METHOD.DAEMON_LINK_PROBE, (params): LinkProbeResult => {
    const { url } = params as { url: string };
    const mime = "application/octet-stream";
    return { verdict: "resource", finalUrl: url, fileName: nameIn(url), mime, totalBytes: PROBED_SIZE };
  });

  core.respond(METHOD.DAEMON_TASK_EDIT_INFO, (params): TaskEditSnapshot | TaskRedownloadInfo => {
    const { taskId, browserSourceOnly } = params as { taskId: string; browserSourceOnly?: boolean };
    return browserSourceOnly ? {} : editSnapshot(core.task(taskId));
  });
  core.respond(METHOD.DAEMON_TASK_EDIT, (params) => {
    const { taskId, expectedRevision, saveDir, fileName, proxyUrl, ...rest } = params as EditTaskParams;
    const task = core.task(taskId);
    const { revision, properties } = editSnapshot(task);
    if (expectedRevision !== revision) throw new BridgeError("conflict", "task was changed elsewhere");
    const { downloadLimitBps, userAgent, authRef, category, tags, scheduledAt } = { ...properties, ...given(rest) };
    core.daemon({
      type: "taskChanged",
      data: {
        ...task,
        ...given({ saveDir, fileName, proxyUrl }),
        properties: { downloadLimitBps, userAgent, authRef, category, tags, scheduledAt },
      },
    });
    return OK;
  });

  core.respond(METHOD.AGENT_LINK_DISPATCH, (): LinkDispatchResult => ({ taskId: nextId("t-linked") }));
  core.respond(METHOD.AGENT_REMOTE_DISPATCH, (params): RemoteDispatchResult => {
    const { toDevice, url, fileName, saveDir } = params as RemoteDispatchParams;
    const at = new Date(core.now).toISOString();
    const task: RemoteTaskDto = {
      id: nextId("remote"),
      fromDevice: "this-phone",
      toDevice,
      url,
      saveDir: saveDir ?? null,
      fileName: fileName || nameIn(url),
      status: "accepted",
      totalBytes: null,
      downloadedBytes: 0,
      speed: 0,
      progress: 0,
      error: null,
      createdAt: at,
      updatedAt: at,
    };
    core.push({ type: "remoteTasksChanged", data: [...core.snapshot.remoteTasks, task] });
    return { task };
  });

  core.respond("session.importStart", (params) => {
    const importId = nextId(`import-${core.hostId}`);
    const items = (params as ImportStart).batches.flatMap((group) =>
      group.items.map((item) => ({ ...group.common, ...item })),
    );
    core.updateImport(importId, { kind: "progress", progress: { total: items.length, done: 0, failed: 0, retry: null } });
    create(items);
    const summary: ImportSummary = {
      total: items.length,
      succeeded: items.length,
      failed: 0,
      notSubmitted: 0,
      cancelled: false,
      firstError: null,
      unfinished: [],
    };
    core.updateImport(importId, { kind: "finished", summary });
    return { importId };
  });
  core.respond("session.importCancel", () => OK);
  core.respond("session.importAck", (params) => {
    core.acknowledgeImport((params as { importId: string }).importId);
    return OK;
  });
}
