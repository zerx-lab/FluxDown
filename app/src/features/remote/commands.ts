// 对远程任务发命令。账号服务收下命令不等于那台设备已经照做：任务状态变化之前如实写「等待确认」。
import { signal, untracked } from "nsh";
import { Haptics } from "nsh/mobile";
import { BridgeError, LOCAL_HOST_ID } from "../../bridge";
import { t } from "../../i18n";
import { buildRemoteView, copyableShareUrl, remoteCan, runRemoteCommands } from "../../shared/downloads";
import { dispatchRoute, dispatchSequentially, linkDispatchParams, remoteDispatchParams, type RemoteTarget } from "../../shared/links";
import { CAPABILITY_AGENT_REMOTE_BATCH, type RemoteTaskDto } from "../../shared/protocol";
import { RpcError } from "../../shared/reducer";
import { confirm, offlineReason, toast } from "../../shell";
import type { SessionRpc } from "../../store";
import type { Phone } from "../devices/phone";
import { nameOrLink } from "../task/name";
import { type Device, failureText, receivers } from "./device";
import { removalOf, removalText, takesFiles } from "./removal";

export type RemoteAction = "pause" | "resume" | "retry" | "delete";

interface Sent {
  action: RemoteAction;
  /** 发出时的状态；一变就说明那台设备有了回应。 */
  from: RemoteTaskDto["status"];
  /** `sending`：命令还没送出；`sent`：已送出，等设备回应；`unconfirmed`：等了很久，或不知道有没有送达。 */
  stage: "sending" | "sent" | "unconfirmed";
}

/** 送出后多久没有回应就不再说「等待」。 */
const CONFIRM_MS = 20_000;

const sent = signal<ReadonlyMap<string, Sent>>(new Map());

function mark(taskId: string, entry: Sent | null): void {
  const next = new Map(untracked(sent));
  if (entry === null) next.delete(taskId);
  else next.set(taskId, entry);
  sent.set(next);
}

/** 这个任务上还没有得到回应的命令。 */
export function pendingCommand(task: RemoteTaskDto): Sent | undefined {
  const entry = sent().get(task.id);
  return entry?.from === task.status ? entry : undefined;
}

/** 设备回应之后调用，避免任务以后回到原状态时又显示旧命令。 */
export function settleCommand(task: RemoteTaskDto): void {
  const entry = untracked(sent).get(task.id);
  if (entry !== undefined && entry.from !== task.status) mark(task.id, null);
}

export const commandSending = (task: RemoteTaskDto): boolean => pendingCommand(task)?.stage === "sending";

export function commandText(task: RemoteTaskDto, device: string): string | null {
  const entry = pendingCommand(task);
  if (entry === undefined || entry.stage === "sending" || entry.action === "delete" || entry.action === "retry") return null;
  if (entry.stage === "unconfirmed") return t("appRemoteUnconfirmed", { device });
  return entry.action === "pause" ? t("appRemotePauseSent", { device }) : t("appRemoteResumeSent", { device });
}

/** 请求发出后断了线或超时：不知道有没有送达。断在引擎与账号服务之间时，引擎会给出 `dispatchDeliveryUncertain`。 */
const uncertain = (error: unknown): boolean =>
  error instanceof BridgeError ||
  (error instanceof RpcError &&
    (error.reason === "dispatchDeliveryUncertain" ||
      (error.reason === undefined && (error.appCode === "unavailable" || error.appCode === "timeout"))));

/** 怎样告诉用户命令失败。 */
export type ReportFailure = (text: string) => void;

export const failureToast: ReportFailure = (text) => {
  Haptics.notification("error");
  toast.show({ tone: "error", text });
};

/** 旧主机不给原因，只说没有这条记录。 */
const taskFailureText = (error: unknown): string =>
  error instanceof RpcError && error.reason === undefined && error.appCode === "notFound" ? t("errReasonRemoteTaskGone") : failureText(error);

/** 送达返回 true。 */
async function command(
  phone: Phone,
  task: RemoteTaskDto,
  action: "pause" | "resume" | "delete",
  fail: ReportFailure,
  deleteFiles = false,
): Promise<boolean> {
  const rpc = untracked(() => phone.rpc());
  if (rpc === null) return false;
  const { remote } = rpc.agent;
  const entry: Sent = { action, from: task.status, stage: "sending" };
  mark(task.id, entry);
  const { failed } = await runRemoteCommands([task.id], action, deleteFiles, {
    batch: untracked(() => phone.data()?.hello())?.capabilities.includes(CAPABILITY_AGENT_REMOTE_BATCH) ?? false,
    command: remote.command,
    commandMany: remote.commandMany,
  });
  const error = failed[0]?.error;
  if (error === undefined) {
    if (action === "delete") {
      mark(task.id, null);
      return true;
    }
    const waiting: Sent = { ...entry, stage: "sent" };
    mark(task.id, waiting);
    setTimeout(() => {
      if (untracked(sent).get(task.id) === waiting) mark(task.id, { ...entry, stage: "unconfirmed" });
    }, CONFIRM_MS);
    return true;
  }
  if (uncertain(error)) {
    mark(task.id, { ...entry, stage: "unconfirmed" });
    fail(t("appRemoteUncertain"));
  } else {
    mark(task.id, null);
    fail(taskFailureText(error));
  }
  return false;
}

async function pauseOrResume(phone: Phone, task: RemoteTaskDto, action: "pause" | "resume", fail: ReportFailure): Promise<void> {
  Haptics.impact("light");
  await command(phone, task, action, fail);
}

/** 先问。文件删得到时才给「删除任务和文件」，否则只能删记录。 */
async function remove(phone: Phone, device: Device, task: RemoteTaskDto, fail: ReportFailure): Promise<boolean> {
  const data = untracked(() => phone.data());
  if (data === null) return false;
  const removal = () =>
    untracked(() => {
      const now = data.agentField("remoteTasks")?.find(({ id }) => id === task.id) ?? task;
      return removalOf(buildRemoteView(now), receivers(data)(task.toDevice));
    });
  const asked = removal();
  const choice = await confirm({
    title: takesFiles(asked)
      ? t("appRemoteDeleteTitle", { name: taskName(task), device: device.name })
      : t("appGroupDeleteTitle", { name: taskName(task) }),
    message: removalText(asked, device.name),
    actions: takesFiles(asked)
      ? [
          { id: "task", label: t("deleteTask"), destructive: true },
          { id: "files", label: t("deleteTaskAndFile"), destructive: true },
        ]
      : [{ id: "task", label: t("appRemoteDeleteRecord"), destructive: true }],
  });
  if (choice === null) return false;
  // 询问期间下载完了或设备离线了，文件已经删不到：按现在的情况重新问。
  if (choice === "files" && !takesFiles(removal())) return remove(phone, device, task, fail);
  return command(phone, task, "delete", fail, choice === "files");
}

export interface DispatchItem {
  url: string;
  fileName: string;
  nameIsHint?: boolean;
}

/** 设备离线时能不能下发：经账号的由服务端排队，上线后开始；只有直连的发不出去。不离线或状态未知时为 null。 */
export function offlineDispatch(target: RemoteTarget | null): "queued" | "blocked" | null {
  if (target?.online !== false) return null;
  return dispatchRoute(target).via === "link" ? "blocked" : "queued";
}

/** 送达后的提示，写明是已经开始还是在等设备上线。 */
export function dispatchedText(target: RemoteTarget, count: number): string {
  if (offlineDispatch(target) === "queued") return t("downloadToDispatchedOffline", { count, device: target.name });
  if (count > 1) return t("downloadToDispatched", { count, device: target.name });
  return t(dispatchRoute(target).via === "link" ? "linkDispatchedToDevice" : "dispatchedToDevice", { device: target.name });
}

/** 直连在线时走直连，否则经账号；规则与 Web 相同。 */
export function sendTo(rpc: SessionRpc, target: RemoteTarget, saveDir: string): (item: DispatchItem) => Promise<string> {
  const route = dispatchRoute(target);
  const { link, remote } = rpc.agent;
  return route.via === "link"
    ? async (item) => (await link.dispatch(linkDispatchParams(route.fingerprint, item, saveDir))).taskId
    : async (item) => (await remote.dispatch(remoteDispatchParams(target.id, item, saveDir))).task.id;
}

/** 协议没有「重试」：按原来的链接、文件名和目录重新下发，成功后移除失败的那条记录。送达返回 true。 */
async function retry(phone: Phone, device: Device, task: RemoteTaskDto, fail: ReportFailure): Promise<boolean> {
  const rpc = untracked(() => phone.rpc());
  const { target } = device;
  if (rpc === null || target === null) return false;
  Haptics.impact("light");
  mark(task.id, { action: "retry", from: task.status, stage: "sending" });
  // 经账号下发，新任务的进度才会出现在这里。
  const byAccount: RemoteTarget = { ...target, linkFingerprint: null, linkOnline: null };
  const send = sendTo(rpc, byAccount, task.saveDir ?? "");
  const item: DispatchItem = { url: task.url, fileName: task.fileName, nameIsHint: true };
  const result = await dispatchSequentially([item], send, new AbortController().signal, () => {});
  mark(task.id, null);
  if (result.ok === 1) {
    toast.show({ text: dispatchedText(byAccount, 1) });
    // 已经重新下发，面板随即关闭：旧记录没删掉时用短提示说明。
    await command(phone, task, "delete", failureToast);
    return true;
  }
  fail(result.failed[0] === undefined ? t("dispatchDeliveryUncertain") : failureText(result.failed[0].reason));
  return false;
}

export const taskName = (task: RemoteTaskDto): string => nameOrLink(task.fileName, task.url);

/** 适用于这个任务的动作，主要的在前。 */
export function actionsFor(task: RemoteTaskDto): RemoteAction[] {
  const view = buildRemoteView(task);
  const actions: RemoteAction[] = [];
  if (remoteCan(view, "pause")) actions.push("pause");
  if (remoteCan(view, "resume")) actions.push("resume");
  if ((task.status === "failed" || task.status === "canceled") && copyableShareUrl(view) !== "") actions.push("retry");
  if (remoteCan(view, "delete")) actions.push("delete");
  return actions;
}

/** 这部手机自己的服务为什么发不了命令；可以发时为 null。 */
export function phoneOffline(phone: Phone): string | null {
  const data = phone.data();
  if (data === null) return t("mobileHostConnConnecting");
  return offlineReason({ hostId: LOCAL_HOST_ID, data })?.title ?? null;
}

/** 现在不能执行的原因；可以执行时为 null。设备在不在线未知时不拦。 */
export function blockedReason(phone: Phone, device: Device, action: RemoteAction): string | null {
  // 删除记录不用等设备；重试是经账号重新下发，设备离线时会排队。
  const needsOnline = action === "pause" || action === "resume";
  return phoneOffline(phone) ?? (needsOnline ? device.receiver.reason : null);
}

/** 任务已被删除，或已重新下发成新任务时返回 true。 */
export async function runAction(
  phone: Phone,
  device: Device,
  task: RemoteTaskDto,
  action: RemoteAction,
  fail: ReportFailure = failureToast,
): Promise<boolean> {
  if (untracked(() => commandSending(task))) return false;
  if (action === "delete") return remove(phone, device, task, fail);
  if (action === "retry") return retry(phone, device, task, fail);
  await pauseOrResume(phone, task, action, fail);
  return false;
}
