// 提交前后要对用户说的话：外部唤起的确认，以及新任务不在眼前时的提示。
import { untracked } from "nsh";
import { fmt, t } from "../../i18n";
import { TASK_STATUS } from "../../shared/protocol";
import { confirm, downloadsVisible, router, switchHost, type ToastOptions } from "../../shell";
import { hosts, session, task } from "../../store";
import { dispatchedText } from "../remote/commands";
import { automaticName } from "../task/names";
import { captureBlocker } from "./capture";
import type { Destination } from "./destinations";
import type { Delivery, NewTaskForm } from "./form";

/** 外部唤起带着 Cookie 等内容发往别处之前先问一句；不能发时把原因留在面板里。 */
export async function allowed(form: NewTaskForm): Promise<boolean> {
  const { capture } = form;
  const blocker = capture === null ? null : await captureBlocker(capture, form);
  if (blocker === null) return true;
  if (!blocker.confirm) {
    form.failure.set(blocker.reason);
    return false;
  }
  const choice = await confirm({
    title: t("appNewConfirmTitle"),
    message: blocker.reason,
    actions: [{ id: "go", label: t("appNewConfirmGo") }],
  });
  return choice === "go";
}

/** 一次提交里影响「什么时候开始」的部分。 */
export interface Plan {
  later: boolean;
  /** Unix 秒，0 为立即开始。 */
  startAt: number;
}

/**
 * 当前主机上的新任务：面板收起后在传输面板里高亮，看得见就不再说。
 * 不会马上开始的只在历史里，不在下载页时也看不见，这两种补一句并能直接打开。
 */
export function createdToast(taskIds: readonly string[], plan: Plan): ToastOptions | null {
  const [taskId] = taskIds;
  if (taskId === undefined) return null;
  const text = untracked(() => {
    if (plan.startAt > 0) return t("appNewAddedAt", { time: fmt.dateTime(plan.startAt) });
    if (plan.later) return t("appNewAddedPaused");
    if (task(taskId)?.status === TASK_STATUS.pending) return t("appNewAddedQueued");
    return downloadsVisible() ? null : t("mobileDownloadStarted");
  });
  return text === null ? null : { text, action: viewAction(taskIds) };
}

/** 一条提示里最多写出这么多个名字。 */
const NAMED = 3;

export function namesOf(names: readonly string[]): string {
  const all = [...new Set(names)];
  const shown = all.slice(0, NAMED).join(t("appListSeparator"));
  return all.length > NAMED ? t("appNewNamesMore", { names: shown, n: all.length }) : shown;
}

/** 没有成功的一个链接。 */
export interface Missed {
  key: string;
  name: string;
  reason: string;
}

/** 一共 `total` 个链接时，写明哪几个因为什么没有成功；原因相同的写在一行。 */
export function missedText(missed: readonly Missed[], total: number): string {
  const reasons = [...new Set(missed.map((item) => item.reason))];
  if (total === 1) return reasons.join("\n");
  const named = (reason: string) => missed.flatMap((item) => (item.reason === reason ? [item.name] : []));
  return reasons.map((reason) => t("appNewIssueLine", { text: namesOf(named(reason)), reason })).join("\n");
}

/** 面板关掉之后才知道没有全部成功：写明原因，发给设备时还要写明是哪几条。`left` 是还没有送到的链接，`unanswered` 没有回音。 */
export function keptText(form: NewTaskForm, destination: Destination, left: readonly string[], unanswered: readonly Delivery[] = []): string {
  const failure = untracked(form.failure);
  if (destination.kind !== "devices") return failure ?? t("dispatchDeliveryUncertain");
  const names = (urls: readonly string[]) => namesOf(urls.map((url) => automaticName(url, "") || url));
  const uncertain = unanswered.map((item) => item.key);
  // 一台没有回音、另一台没有送到时，原因里写着是哪台。
  const unsent = left.filter((url) => !uncertain.includes(url));
  return [
    ...(uncertain.length === 0 ? [] : [t("appNewUncertainNames", { names: names(uncertain) })]),
    ...(unsent.length === 0 ? [] : [t("appNewUnsentNames", { names: names(unsent) })]),
    ...(failure === null ? [] : [failure]),
  ].join("\n");
}

/** 打开刚建好的任务；几个时去下载列表。不知道是哪个时没有。 */
export function viewAction(taskIds: readonly string[]): ToastOptions["action"] {
  const [taskId] = taskIds;
  if (taskId === undefined) return undefined;
  const show = () => (taskIds.length === 1 ? router.open({ name: "task", taskId }, "downloads") : router.showDownloads());
  return { label: t("appView"), onPress: show };
}

/** 任务不在当前主机上时，关闭面板后说明它去了哪里。 */
export function elsewhereToast(form: NewTaskForm): ToastOptions | null {
  const destination = form.destination();
  if (destination.kind === "devices") {
    const { values } = destination;
    if (values.length > 1) return { text: t("appNewSentMany", { n: values.length }) };
    const device = form.devices().find((item) => item.value === values[0]);
    return device === undefined ? null : { text: dispatchedText(device, form.links().length) };
  }
  const { hostId } = destination;
  if (hostId === session.hostId()) return null;
  return {
    text: t("appNewAddedElsewhere", { host: hosts.name(hostId) }),
    action: { label: t("appNewSwitchThere"), onPress: () => void switchHost(hostId) },
  };
}
