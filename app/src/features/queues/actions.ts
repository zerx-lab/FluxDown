// 对队列的写操作：新建、删除、启停、移动任务、保存顺序。
import { signal, untracked } from "nsh";
import { Haptics } from "nsh/mobile";
import { LOCAL_HOST_ID } from "../../bridge";
import { t } from "../../i18n";
import type { QueueDto, TaskDto } from "../../shared/protocol";
import { MAIN_QUEUE_ID } from "../../shared/protocol";
import { confirm, type PageHost, reasonOf, toast } from "../../shell";
import { daemonField, hosts, queueCount, session, settings } from "../../store";
import { lastOrder, orderKey, type PendingOrder, type PendingOrders, queueOf } from "./model";
import { hostName, labelOf } from "./text";

/** 随主机走的面板传它打开时的主机，写操作只发给那一台。 */
type QueueHost = Pick<PageHost, "hostId" | "data" | "rpc">;

const listed = (host: QueueHost): readonly QueueDto[] => untracked(() => host.data.daemonField("queues") ?? []);

/** 新建下载默认放入的队列；没有设置或已被删除时是主队列。 */
export function defaultQueueId(): string {
  const wanted = settings.text("default_queue_id");
  return daemonField("queues")?.some((queue) => queue.queueId === wanted) ? wanted : MAIN_QUEUE_ID;
}

/** 名称不能用的原因；`except` 是正在改名的队列。 */
export function nameProblem(host: QueueHost, name: string, except?: string): string | null {
  const wanted = name.trim();
  if (wanted === "") return t("queueNameRequired");
  const taken = listed(host).some((queue) => queue.queueId !== except && labelOf(queue) === wanted);
  return taken ? t("appQueueNameTaken") : null;
}

export class QueueNotCreated extends Error {}

const SNAPSHOT_WAIT_MS = 2000;
const SNAPSHOT_POLL_MS = 50;

/** 新建队列并返回 id；快照里已有它，可以直接打开。失败时拒绝。 */
export async function createQueue(host: QueueHost, name: string): Promise<string> {
  const { queue: rpc } = host.rpc.daemon;
  const before = new Set(listed(host).map((queue) => queue.queueId));
  await rpc.create({
    name: name.trim(),
    speedLimitKbps: 0,
    uploadLimitKbps: 0,
    maxConcurrent: 0,
    defaultSaveDir: "",
    defaultSegments: 0,
    defaultUserAgent: "",
  });
  // 主机不返回 id，写库失败也照常应答：从列表里找出新增的那个。
  const created = (await rpc.list()).find((queue) => !before.has(queue.queueId) && queue.name === name.trim());
  if (created === undefined) throw new QueueNotCreated();
  const deadline = Date.now() + SNAPSHOT_WAIT_MS;
  while (!listed(host).some((queue) => queue.queueId === created.queueId) && Date.now() < deadline) {
    // NSH 的类型库没有 `Promise.withResolvers`。
    await new Promise((resolve) => setTimeout(resolve, SNAPSHOT_POLL_MS));
  }
  return created.queueId;
}

export const createFailureText = (error: unknown, host: string): string =>
  error instanceof QueueNotCreated ? t("appQueueCreateFailed") : reasonOf(error, host);

/** 确认后删除；返回是否已删除。 */
export async function deleteQueue(queue: QueueDto): Promise<boolean> {
  const name = labelOf(queue);
  const { rpc } = session;
  const host = hostName();
  const { title, message } = untracked(() => {
    const total = queueCount(queue.queueId).total;
    const hostId = session.hostId();
    const lines = [total > 0 ? t("appQueueDeleteMoves", { n: total }) : t("appQueueDeleteEmpty")];
    if (defaultQueueId() === queue.queueId) lines.push(t("appQueueDeleteDefault"));
    return {
      title:
        hostId === LOCAL_HOST_ID
          ? t("appQueueDeleteTitle", { name })
          : t("appQueueDeleteTitleOn", { name, host: hosts.name(hostId) }),
      message: lines.join("\n"),
    };
  });
  const choice = await confirm({ title, message, actions: [{ id: "delete", label: t("deleteQueueAction"), destructive: true }] });
  if (choice === null) return false;
  try {
    await rpc.daemon.queue.delete({ queueId: queue.queueId });
  } catch (error) {
    Haptics.notification("error");
    toast.show({ tone: "error", text: reasonOf(error, host) });
    return false;
  }
  toast.show({ text: t("queueDeletedToast", { name }) });
  return true;
}

/** 启动或停止队列；结果直接显示在界面上，只有失败才提示。 */
export async function setRunning(queueId: string, running: boolean): Promise<void> {
  const { queue: rpc } = session.rpc.daemon;
  const host = hostName();
  Haptics.impact("light");
  try {
    await (running ? rpc.start({ queueId }) : rpc.stop({ queueId }));
  } catch (error) {
    Haptics.notification("error");
    toast.show({ tone: "error", text: reasonOf(error, host) });
  }
}

export interface MoveResult {
  moved: number;
  /** 没有移动成功的任务。 */
  failed: string[];
  /** 第一个失败的原因。 */
  error: unknown;
}

const MOVE_LANES = 6;

/** 逐个移动（协议没有批量方法）；已在目标队列或已不存在的任务跳过。不拒绝。 */
export async function moveTasks(host: QueueHost, taskIds: readonly string[], queueId: string): Promise<MoveResult> {
  const { queue: rpc } = host.rpc.daemon;
  const moving = untracked(() =>
    taskIds
      .map((taskId) => host.data.peekTask(taskId))
      .filter((current) => current !== undefined && queueOf(current) !== queueId) as TaskDto[],
  );
  // 主机把移入的任务接在队尾，但旧主机不推送新的顺序号。只对已在目标队列的任务有效，没有移成的不受影响。
  const last = untracked(() => lastOrder(host.data.daemonField("tasks") ?? [], queueId, pendingOrders()));
  addOrders(
    host.hostId,
    moving.map((item, index) => [
      orderKey(queueId, item.taskId),
      { before: item.queueOrder, order: last + 1 + index, manual: false },
    ]),
  );
  const waiting = moving.map((item) => item.taskId);
  const result: MoveResult = { moved: 0, failed: [], error: null };
  let next = 0;
  const lane = async (): Promise<void> => {
    while (next < waiting.length) {
      const taskId = waiting[next];
      next += 1;
      try {
        await rpc.moveTask({ taskId, queueId });
        result.moved += 1;
      } catch (error) {
        result.error ??= error;
        result.failed.push(taskId);
      }
    }
  };
  await Promise.all(Array.from({ length: Math.min(MOVE_LANES, waiting.length) }, lane));
  return result;
}

// —— 等待顺序 ——

const NO_ORDERS: PendingOrders = new Map();

/** 只记当前主机的；换主机后会重新载入快照，不再需要。 */
const submitted = signal<{ hostId: string; orders: PendingOrders }>({ hostId: "", orders: NO_ORDERS });

/** 主机已经收到、还没有推送回来的顺序号。 */
export const pendingOrders = (): PendingOrders => {
  const { hostId, orders } = submitted();
  return hostId === session.hostId() ? orders : NO_ORDERS;
};

function addOrders(hostId: string, entries: Iterable<[key: string, entry: PendingOrder]>): void {
  untracked(() => {
    if (session.hostId() === hostId) submitted.set({ hostId, orders: new Map([...pendingOrders(), ...entries]) });
  });
}

/** 提交完整的新顺序：先在界面生效，失败时恢复原来的顺序并拒绝。 */
export async function saveOrder(queueId: string, tasks: readonly TaskDto[]): Promise<void> {
  const { queue: rpc } = session.rpc.daemon;
  const hostId = untracked(() => session.hostId());
  const previous = untracked(pendingOrders);
  const entries = tasks.map((item, index): [string, PendingOrder] => [
    orderKey(queueId, item.taskId),
    { before: item.queueOrder, order: index + 1, manual: true },
  ]);
  addOrders(hostId, entries);
  try {
    await rpc.reorder({ queueId, taskIds: tasks.map((item) => item.taskId) });
  } catch (error) {
    if (untracked(() => session.hostId()) === hostId) {
      const orders = new Map(untracked(pendingOrders));
      for (const [key, entry] of entries) {
        // 期间又排过的留给后一次。
        if (orders.get(key) !== entry) continue;
        const before = previous.get(key);
        if (before === undefined) orders.delete(key);
        else orders.set(key, before);
      }
      submitted.set({ hostId, orders });
    }
    throw error;
  }
}
