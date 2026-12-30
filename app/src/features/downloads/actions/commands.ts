// 对主机发出的任务命令：暂停、继续、删除、优先、重新下载。都不拒绝，失败与跳过的在这里提示。
//
// 除 `deleteTasks` 外都答复 `true` = 对全部目标生效；用户取消、部分失败、有任务被跳过时为 `false`。
// 每个命令一开始就取定主机：等用户确认期间换了主机，命令仍发往原来那台，会话已经关闭时按失败提示。
import { untracked } from "nsh";
import { Haptics } from "nsh/mobile";
import { LOCAL_HOST_ID } from "../../../bridge";
import { t, translate } from "../../../i18n";
import { type DownloadTaskView, localKey, queueLabel, remoteCan, runRemoteCommands } from "../../../shared/downloads";
import { CAPABILITY_AGENT_REMOTE_BATCH, TASK_STATUS, type TaskDto } from "../../../shared/protocol";
import { confirm, lostRequestText, reasonOf, resumeAllText, router, taskBlock, toast } from "../../../shell";
import { hosts, session } from "../../../store";
import type { HostSession } from "../../../store/hostSession";
import { receivers } from "../../remote/device";
import { removalOf, takesFiles } from "../../remote/removal";
import { nameOrLink } from "../../task/name";
import { expectMoves } from "../rowMotion";
import { attempt, each, merge, NOTHING, type Outcome, report, reportFailure, split, withSkipped } from "./outcome";
import { expectReplacements, settleReplacement } from "./replacements";
import { hasFile, hasPartial, pausable, resumable, seeding, stateOf } from "./rules";

/** 发命令要用到的部分；页面与面板的 `usePageHost()` 也能直接传进来。 */
type CommandHost = Pick<HostSession, "data" | "rpc">;

/** 影响另一台机器时写出它的名字；就是这台手机时为 `null`。 */
export function otherHost(hostId: string = session.hostId()): string | null {
  return hostId === LOCAL_HOST_ID ? null : hosts.name(hostId);
}

const nameOf = ({ hostId }: HostSession): string => untracked(() => hosts.name(hostId));

/** 主机自己的全部任务，不含下发到其他设备的。扫全表，不随任务变化更新，只在用户操作时用。 */
const tasksOf = ({ data }: CommandHost): readonly TaskDto[] => data.current?.daemon.tasks ?? [];

const sleep = (ms: number): Promise<void> => new Promise((resolve) => setTimeout(resolve, ms));

const SETTLE_POLL_MS = 150;
const SETTLE_POLLS = 10;

/** 还在列表里的任务。删除的推送可能晚于答复，等它到齐再数。 */
async function stillListed({ data }: CommandHost, taskIds: readonly string[]): Promise<readonly string[]> {
  let left = taskIds;
  for (let poll = 0; poll < SETTLE_POLLS && left.length > 0; poll += 1) {
    await sleep(SETTLE_POLL_MS);
    const next = left.filter((taskId) => data.peekTask(taskId) !== undefined);
    if (next.length === left.length && poll > 0) break;
    left = next;
  }
  return left;
}

// —— 下发到其他设备的任务 ——

/** 其他设备上的任务，经账号转发。 */
function commandRemote(
  { data, rpc }: CommandHost,
  views: readonly DownloadTaskView[],
  action: "pause" | "resume" | "delete",
  deleteFiles = false,
): Promise<Outcome> {
  if (views.length === 0) return Promise.resolve(NOTHING);
  const { remote } = rpc.agent;
  return runRemoteCommands(views.map((view) => view.taskId), action, deleteFiles, {
    batch: untracked(() => data.hello())?.capabilities.includes(CAPABILITY_AGENT_REMOTE_BATCH) ?? false,
    command: remote.command,
    commandMany: remote.commandMany,
  }).then(({ done, failed }) => ({ done, failed: failed.length, error: failed[0]?.error ?? null }));
}

/** 可以 `action` 的远程任务；所在设备收不到命令的先排除，并说明原因。 */
function splitRemote({ data }: CommandHost, views: readonly DownloadTaskView[], action: "pause" | "resume") {
  const receiver = untracked(() => receivers(data));
  return split(
    views.filter((view) => remoteCan(view, action)),
    (view) => receiver(view.toDevice).reason,
  );
}

// —— 当前主机上的任务 ——

export async function pauseTasks(tasks: readonly TaskDto[], remote: readonly DownloadTaskView[] = []): Promise<boolean> {
  const host = session.current();
  Haptics.impact("light");
  const taskIds = tasks.filter(pausable).map((task) => task.taskId);
  const { ready, skipped } = splitRemote(host, remote, "pause");
  expectMoves(taskIds.map(localKey));
  const { task: rpc } = host.rpc.daemon;
  const outcomes = await Promise.all([
    attempt(taskIds.length, () => (taskIds.length === 1 ? rpc.pause({ taskId: taskIds[0]! }) : rpc.pauseMany(taskIds))),
    commandRemote(host, ready, "pause"),
  ]);
  return report(outcomes.reduce(merge), (n) => t("appPausedCount", { n }), { host: nameOf(host), skipped });
}

/**
 * 失败的任务由此重试。主机现在不会下载的先排除，并说明原因。
 * 表单提交的下载会把请求再发一次，可能用掉一次性的额度，先确认；主机的批量继续不碰它们，要逐个发。
 */
export async function resumeTasks(tasks: readonly TaskDto[], remote: readonly DownloadTaskView[] = []): Promise<boolean> {
  const host = session.current();
  const { ready, skipped } = split(tasks.filter(resumable), taskBlock);
  const forms = ready.filter((task) => task.requestMethod !== "");
  if (forms.length > 0) {
    const method = forms[0]!.requestMethod;
    const choice = await confirm({
      title: t("postReplayConfirmTitle", { method }),
      message: t("postReplayConfirmDesc", { method }),
      actions: [{ id: "replay", label: t("postReplayConfirmAction") }],
    });
    if (choice === null) return false;
  }
  Haptics.impact("light");
  const taskIds = ready.filter((task) => task.requestMethod === "").map((task) => task.taskId);
  const away = splitRemote(host, remote, "resume");
  expectMoves(ready.map((task) => localKey(task.taskId)));
  const { task: rpc } = host.rpc.daemon;
  const outcomes = await Promise.all([
    attempt(taskIds.length, () => (taskIds.length === 1 ? rpc.resume({ taskId: taskIds[0]! }) : rpc.resumeMany(taskIds))),
    each(forms, ({ taskId }) => rpc.resume({ taskId })),
    commandRemote(host, away.ready, "resume"),
  ]);
  return report(outcomes.reduce(merge), (n) => t("appResumedCount", { n }), {
    host: nameOf(host),
    skipped: new Map([...skipped, ...away.skipped]),
  });
}

/**
 * 没删掉的任务仍在列表里，原因由调用方提示。
 * `deleteFiles` 只发给收得到的设备，其余远程任务只删记录；确认面板按同一判断写明。
 * `host` 是这些任务所在的主机；先询问再删除的，要传询问之前的那台。
 */
export async function deleteTasks(
  taskIds: readonly string[],
  remote: readonly DownloadTaskView[],
  deleteFiles: boolean,
  host: CommandHost = session.current(),
): Promise<Outcome> {
  expectMoves([...taskIds.map(localKey), ...remote.map((view) => view.key)]);
  const { task: rpc } = host.rpc.daemon;
  const local = attempt(taskIds.length, () => rpc.deleteMany([...taskIds], deleteFiles)).then(async (outcome) => {
    if (outcome.failed < 2) return outcome;
    // 主机只回报「有任务没删掉」，不说是几个。
    const failed = Math.max(1, (await stillListed(host, taskIds)).length);
    return { ...outcome, done: taskIds.length - failed, failed };
  });
  const receiver = untracked(() => receivers(host.data));
  const withFiles = (view: DownloadTaskView): boolean => deleteFiles && takesFiles(removalOf(view, receiver(view.toDevice)));
  const outcomes = await Promise.all([
    local,
    commandRemote(host, remote.filter(withFiles), "delete", true),
    commandRemote(
      host,
      remote.filter((view) => !withFiles(view)),
      "delete",
    ),
  ]);
  return outcomes.reduce(merge);
}

/** 同一个任务再调用一次就是取消。 */
export async function toggleBoost(task: TaskDto): Promise<boolean> {
  const host = session.current();
  const boosted = untracked(() => host.data.taskView(task.taskId)?.boosted === true);
  Haptics.impact("light");
  const outcome = await attempt(1, () => host.rpc.daemon.queue.boost({ id: task.taskId }));
  const sent = report(outcome, () => "", { host: nameOf(host) });
  if (sent) toast.show({ text: boosted ? t("appBoostOff") : t("appBoostOn") });
  return sent;
}

/** 有文件或下到一半的数据会被删掉时先确认；都没有就直接开始。主机现在不会下载的先排除，并说明原因。 */
export async function redownloadTasks(tasks: readonly TaskDto[]): Promise<boolean> {
  if (tasks.some((task) => task.recordFlv)) return false;
  const host = session.current();
  const { ready, skipped } = split(tasks, taskBlock);
  if (ready.some((task) => hasFile(task) || hasPartial(task))) {
    const other = untracked(() => otherHost(host.hostId));
    const [first] = ready;
    const title =
      ready.length === 1 && first !== undefined
        ? t("appRedownloadTitle", { name: first.fileName })
        : t("appRedownloadTitleMany", { n: ready.length });
    const message = other === null ? t("appRedownloadMessage") : t("appRedownloadMessageOn", { host: other });
    const choice = await confirm({
      title,
      message,
      actions: [{ id: "redownload", label: t("redownloadTask"), destructive: true }],
    });
    if (choice === null) return false;
  }
  expectMoves(ready.map((task) => localKey(task.taskId)));
  expectReplacements(ready.map((task) => task.taskId));
  const resyncs = untracked(() => host.data.resyncs());
  const failures = new Map<TaskDto, unknown>();
  const outcome = await each(ready, async (task) => {
    try {
      const { taskId } = await host.rpc.call<{ taskId: string }>("session.redownloadTask", {
        taskId: task.taskId,
        // 重放此刻的来源；没有写的字段由核心按原任务与全局设置决定。
        request: {
          url: task.url,
          fileName: task.fileName,
          saveDir: task.saveDir,
          queueId: task.queueId,
          referrer: task.referrer,
          proxyUrl: task.proxyUrl,
          checksum: task.checksum,
          ignoreTlsErrors: task.ignoreTlsErrors,
        },
      });
      settleReplacement(task.taskId, taskId);
    } catch (error) {
      settleReplacement(task.taskId, null);
      failures.set(task, error);
      throw error;
    }
  });
  if (await offerRecreate(host, failures)) return false;
  if ([...failures.values()].some((error) => lostRequestText(error, "") !== null)) {
    void offerAfterReconnect(host, failures, resyncs);
  }
  return report(outcome, (n) => t("appRedownloadedCount", { n }), { host: nameOf(host), skipped });
}

const sourceOf = (task: TaskDto): string => task.originUrl || task.url;

/**
 * 没能重新下载、自己也已经不在的任务。只有旧主机会这样：它先删除，再由这边新建。
 * 列表里另有同一个链接的任务时不算：新建其实成功了，只是没收到答复。
 */
async function lostTasks(host: CommandHost, failed: readonly TaskDto[]): Promise<TaskDto[]> {
  const listed = new Set(await stillListed(host, failed.map((task) => task.taskId)));
  const gone = failed.filter((task) => !listed.has(task.taskId));
  if (gone.length === 0) return [];
  const links = new Set(tasksOf(host).flatMap((task) => [task.url, sourceOf(task)]));
  return gone.filter((task) => !links.has(task.url) && !links.has(sourceOf(task)));
}

/** 任务没了，链接还在这里：给出用它新建的入口。都还在时什么也不做，返回 `false`。 */
async function offerRecreate(host: HostSession, failures: ReadonlyMap<TaskDto, unknown>): Promise<boolean> {
  const lost = await lostTasks(host, [...failures.keys()]);
  const [first] = lost;
  if (first === undefined) return false;
  const name = nameOf(host);
  const error = failures.get(first);
  // 此时已经知道结果，不能再说「不确定有没有生效」。
  const reason =
    lostRequestText(error, name) === null ? reasonOf(error, name) : t("appRedownloadNoAnswer", { host: name });
  const links = [...new Set(lost.map(sourceOf))];
  Haptics.notification("error");
  toast.show({
    tone: "error",
    text:
      lost.length === 1
        ? t("appRedownloadLost", { name: nameOrLink(first.fileName, sourceOf(first)), reason })
        : t("appRedownloadLostMany", { n: lost.length, reason }),
    action: {
      label: t("appRedownloadRecreate"),
      onPress: () => router.present({ name: "newTask", text: links.join("\n") }),
    },
  });
  return true;
}

const RECONNECT_POLL_MS = 1000;
/** 五分钟还没连上就不再等。 */
const RECONNECT_POLLS = 300;

/** 断线时列表停在过去，原任务在不在要等重新连上、收全列表才知道。`resyncs` 取自发请求之前。 */
async function offerAfterReconnect(
  host: HostSession,
  failures: ReadonlyMap<TaskDto, unknown>,
  resyncs: number,
): Promise<void> {
  for (let poll = 0; poll < RECONNECT_POLLS; poll += 1) {
    await sleep(RECONNECT_POLL_MS);
    if (session.current() !== host) return;
    if (host.data.resyncs() === resyncs || host.data.phase() !== "ready") continue;
    await offerRecreate(host, failures);
    return;
  }
}

// —— 任务组：结果在行里看得见，只提示失败与跳过的 ——

function membersOf({ data }: HostSession, groupId: string): TaskDto[] {
  return untracked(() => data.groupTaskIds(groupId))
    .map((taskId) => data.peekTask(taskId))
    .filter((task) => task !== undefined);
}

export async function pauseGroup(groupId: string): Promise<boolean> {
  const host = session.current();
  Haptics.impact("light");
  expectMoves(membersOf(host, groupId).map((task) => localKey(task.taskId)));
  const outcome = await attempt(1, () => host.rpc.daemon.group.pause({ groupId }));
  return report(outcome, () => "", { host: nameOf(host) });
}

/** 主机继续整组时不声不响地略过表单提交与现在不会下载的成员；有这样的成员就由这边逐类处理。 */
export async function resumeGroup(groupId: string): Promise<boolean> {
  const host = session.current();
  const members = membersOf(host, groupId).filter(resumable);
  if (members.some((task) => task.requestMethod !== "" || taskBlock(task) !== null)) return resumeTasks(members);
  Haptics.impact("light");
  expectMoves(members.map((task) => localKey(task.taskId)));
  const outcome = await attempt(1, () => host.rpc.daemon.group.resume({ groupId }));
  return report(outcome, () => "", { host: nameOf(host) });
}

/** 只重试失败的成员；都只能回到浏览器重新下载时说明原因。 */
export async function retryGroup(groupId: string): Promise<boolean> {
  const failed = membersOf(session.current(), groupId).filter((task) => stateOf(task) === "failed" && resumable(task));
  if (failed.length > 0) return resumeTasks(failed);
  toast.show({ text: t("appRetryInBrowser") });
  return false;
}

// —— 整台主机 ——

/** 「全部暂停」有没有可做的。 */
export function canPauseAll(): boolean {
  const { queues, transfers } = session.current().data;
  return transfers.ids().length > 0 || queues.someStartable(pausable);
}

/**
 * 没有正在下载的也照样发：主机可能还有等着自动重试的任务要停下。
 * 列表在眼前时结果看得见；看不见列表的入口（搜索）给 `announce`，写明停下了几个。
 */
export async function pauseAll({ announce = false }: { announce?: boolean } = {}): Promise<boolean> {
  const host = session.current();
  const tasks = tasksOf(host);
  // 主机把已完成但还在工作的任务也一并停下，只有它们时总要说一声。
  const quiet = !announce && tasks.some(pausable);
  const stopping = quiet ? 0 : tasks.filter((task) => pausable(task) || seeding(task)).length;
  Haptics.impact("light");
  expectMoves("all");
  const sent = report(await attempt(1, host.rpc.daemon.task.pauseAll), () => "", { host: nameOf(host) });
  if (!sent || quiet) return sent;
  toast.show({ text: stopping > 0 ? t("appPausedCount", { n: stopping }) : t("appPauseAllNone") });
  return stopping > 0;
}

/**
 * 主机的「全部恢复」不碰一个已暂停任务的原因，会恢复时为 `null`。规则与引擎的 `resume_all_eligible` 一致：
 * 停着的队列要由用户启动，表单提交的不成批重放；不认识的队列按运行中算。
 */
function resumeAllSkips({ data }: HostSession): (task: TaskDto) => string | null {
  const stopped = new Map(
    (data.daemonField("queues") ?? [])
      .filter((queue) => !queue.isRunning)
      .map((queue) => [queue.queueId, t("appQueueStopped", { name: queueLabel(translate, queue) })]),
  );
  const form = t("appResumeFormSingly");
  return (task) => stopped.get(task.queueId) ?? (task.requestMethod === "" ? taskBlock(task) : form);
}

/** 「全部恢复」有没有可做的。 */
export function canResumeAll(): boolean {
  const host = session.current();
  const skips = resumeAllSkips(host);
  return host.data.queues.someStartable((task) => stateOf(task) === "paused" && skips(task) === null);
}

/** 写明恢复了几个；还有没恢复的，写明几个、为什么。 */
export async function resumeAll(): Promise<boolean> {
  const host = session.current();
  const tasks = tasksOf(host);
  const { ready, skipped } = split(
    tasks.filter((task) => stateOf(task) === "paused"),
    resumeAllSkips(host),
  );
  const text = resumeAllText(tasks, ready.length > 0 ? t("appResumedCount", { n: ready.length }) : null);
  Haptics.impact("light");
  expectMoves("all");
  const { failed, error } = await attempt(1, host.rpc.daemon.task.resumeAll);
  if (failed > 0) {
    reportFailure(error, nameOf(host));
    return false;
  }
  toast.show({ text: skipped.size > 0 ? withSkipped(text, skipped) : (text ?? t("appResumeAllNone")) });
  return text !== null && skipped.size === 0;
}

/** 只移除记录，文件保留；主机还在为它工作的任务不算在内。 */
export async function clearFinished(): Promise<boolean> {
  const host = session.current();
  const finished = tasksOf(host).filter((task) => task.status === TASK_STATUS.completed && !seeding(task));
  if (finished.length === 0) {
    toast.show({ text: t("mobileClearFinishedNone") });
    return false;
  }
  const other = untracked(() => otherHost(host.hostId));
  const choice = await confirm({
    title: other === null ? t("mobileClearFinishedTitle") : t("appClearFinishedTitleOn", { host: other }),
    message: t("mobileClearFinishedMessage", { n: finished.length }),
    actions: [{ id: "clear", label: t("mobileClearFinishedAction", { n: finished.length }), destructive: true }],
  });
  if (choice === null) return false;
  const outcome = await deleteTasks(finished.map((task) => task.taskId), [], false, host);
  return report(outcome, (n) => t("appDeletedCount", { n }), { host: nameOf(host) });
}
