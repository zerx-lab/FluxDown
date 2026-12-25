// 队列测试的公共部分：能应答 `daemon.queue.*` 的假主机，改动经事件推回界面。
import { createFakeHost, type FakeHost } from "../../../bridge/fake/host";
import { sampleTask } from "../../../bridge/fake/samples";
import type { QueueDto, QueueIdParams, QueueInput, QueueMoveTaskParams, QueueScheduleParams, TaskDto } from "../../../shared/protocol";
import { openFixture, type ScreenOptions, type Shell } from "../../../shell/__tests__/harness";

export const queue = (queueId: string, position: number, patch: Partial<QueueDto> = {}): QueueDto => ({
  queueId,
  name: queueId,
  speedLimitKbps: 0,
  uploadLimitKbps: 0,
  maxConcurrent: 0,
  defaultSaveDir: "",
  position,
  defaultSegments: 0,
  defaultUserAgent: "",
  isRunning: true,
  scheduleEnabled: false,
  scheduleStart: "",
  scheduleStop: "",
  scheduleDays: 127,
  ...patch,
});

export interface Opened extends Shell {
  queues(): readonly QueueDto[];
  /** 扣住这个方法接下来的请求，`release` 之后主机才处理。假主机是同步应答的，不能返回 Promise。 */
  hold(method: string): Hold;
}

export interface Hold {
  /** 请求已经发出。 */
  arrived(): boolean;
  release(): void;
}

export interface OpenOptions {
  night?: Partial<QueueDto>;
  /** 夜间队列里等待的任务名。 */
  waiting?: readonly string[];
  /** 新主机移动任务后推送带新顺序号的任务，旧主机只推送归属。 */
  pushesOrder?: boolean;
  screen?: ScreenOptions;
}

function installQueues(fake: FakeHost, options: OpenOptions): void {
  const core = fake.core();
  const { snapshot } = core;
  const extra: TaskDto[] = (options.waiting ?? []).map((name, index) =>
    sampleTask({ taskId: name, fileName: `${name}.bin`, status: 2, queueId: "q-night", queueOrder: index + 1 }),
  );
  core.replace({
    ...snapshot,
    daemon: {
      ...snapshot.daemon,
      tasks: [...snapshot.daemon.tasks, ...extra],
      queues: [
        queue("main", 0, { name: "Main Queue" }),
        queue("later", 1, { name: "Later", isRunning: false }),
        queue("q-night", 2, { name: "夜间", isRunning: false, ...options.night }),
      ],
    },
  });
  const publish = (queues: QueueDto[]) => core.daemon({ type: "engine", data: { type: "queuesChanged", queues } });
  const change = (queueId: string, patch: Partial<QueueDto>) =>
    publish(core.snapshot.daemon.queues.map((item) => (item.queueId === queueId ? { ...item, ...patch } : item)));
  const ok = { ok: true };
  core.respond("daemon.queue.list", () => core.snapshot.daemon.queues);
  core.respond("daemon.queue.create", (params) => {
    const input = params as QueueInput;
    publish([...core.snapshot.daemon.queues, queue(`q-${input.name}`, core.snapshot.daemon.queues.length, input)]);
    return ok;
  });
  core.respond("daemon.queue.update", (params) => {
    const { queueId, ...patch } = params as QueueInput & { queueId: string };
    change(queueId, patch);
    return ok;
  });
  core.respond("daemon.queue.schedule", (params) => {
    const { queueId, enabled, startTime = "", stopTime = "", days = 127 } = params as QueueScheduleParams;
    change(queueId, {
      scheduleEnabled: enabled && (startTime !== "" || stopTime !== ""),
      scheduleStart: startTime,
      scheduleStop: stopTime,
      scheduleDays: days,
    });
    return ok;
  });
  for (const [method, isRunning] of [["daemon.queue.start", true], ["daemon.queue.stop", false]] as const) {
    core.respond(method, (params) => {
      const { queueId } = params as QueueIdParams;
      change(queueId, { isRunning });
      return ok;
    });
  }
  core.respond("daemon.queue.delete", (params) => {
    const { queueId } = params as QueueIdParams;
    publish(core.snapshot.daemon.queues.filter((item) => item.queueId !== queueId));
    return ok;
  });
  core.respond("daemon.queue.reorder", () => ok);
  core.respond("daemon.queue.moveTask", (params) => {
    const { taskId, queueId = "main" } = params as QueueMoveTaskParams;
    core.daemon({ type: "engine", data: { type: "taskQueueChanged", taskId, queueId } });
    if (options.pushesOrder) {
      const orders = core.snapshot.daemon.tasks.filter((item) => item.queueId === queueId && item.taskId !== taskId).map((item) => item.queueOrder);
      core.daemon({ type: "taskChanged", data: { ...core.task(taskId), queueOrder: Math.max(0, ...orders) + 1 } });
    }
    return ok;
  });
}

export async function openQueues(options: OpenOptions = {}): Promise<Opened> {
  const fake = createFakeHost();
  installQueues(fake, options);
  const holds = new Map<string, { arrived: boolean; released: Promise<void> }>();
  const invoke = fake.handlers["core.invoke"];
  fake.handlers["core.invoke"] = async (args) => {
    const held = holds.get((args as { method: string }).method);
    if (held !== undefined) {
      held.arrived = true;
      await held.released;
    }
    return invoke(args);
  };
  const hold = (method: string): Hold => {
    let release = (): void => undefined;
    const entry = { arrived: false, released: new Promise<void>((resolve) => (release = resolve)) };
    holds.set(method, entry);
    return { arrived: () => entry.arrived, release };
  };
  const shell = await openFixture(fake, "./fixtures/queues.tsx", { height: 2400, ...options.screen });
  return { ...shell, hold, queues: () => fake.core().snapshot.daemon.queues };
}
