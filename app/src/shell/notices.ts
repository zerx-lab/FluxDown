// 应用在前台时，外壳交给界面提示的结果：免打扰下载已处理、任务下载完成。
import { untracked } from "nsh";
import { Haptics } from "nsh/mobile";
import type { CaptureSettled, CompletedNotice, OpenTarget } from "../bridge";
import { t } from "../i18n";
import { buildRemoteTargets, resolveTargetValue } from "../shared/links";
import { agent, session } from "../store";
import { openTarget } from "./open";
import { activeTab, downloadsVisible, topOf } from "./stacks";
import { isToastShown, showToast, type ToastOptions, toast } from "./toast";

/** 几个任务接连完成时只震一次。 */
const HAPTIC_GAP_MS = 1000;
let lastHaptic = 0;

/** 最近一条回执提示：已经合并了几个结果，其中有没有没确认送达的。 */
let settled = { toast: 0, key: "", count: 0, uncertain: false };

/** 同类结果接连到来（如在网页里一次选了很多项）时并成一条，原地改数目；收起后再来的重新数。 */
export function showSettled(event: CaptureSettled): void {
  const key = [event.result === "created", event.hostId, event.target].join(" ");
  const merged = settled.key === key && isToastShown(settled.toast);
  const count = merged ? settled.count + 1 : 1;
  // 有一个没确认送达，提醒就要留住，不被发往同一台设备的下一个成功换掉。
  const uncertain = event.result === "uncertain" || (merged && settled.uncertain);
  // 从成功变成提醒时另起一条，读屏才会念出来。
  const id = merged && uncertain === settled.uncertain ? settled.toast : undefined;
  const options = settledToast(uncertain ? { ...event, result: "uncertain" } : event, count);
  settled = { toast: showToast(options, id), key, count, uncertain };
}

function settledToast({ result, hostId, taskId, target }: CaptureSettled, count: number): ToastOptions {
  switch (result) {
    case "created": {
      const single: OpenTarget | null = taskId === null ? null : { target: "task", hostId, taskId };
      const view: OpenTarget | null = count > 1 ? { target: "downloads", hostId } : single;
      return {
        tone: "success",
        text: count > 1 ? t("mobileDownloadStartedN", { n: count }) : t("mobileDownloadStarted"),
        action: view === null ? undefined : { label: t("appView"), onPress: () => void openTarget(view) },
      };
    }
    case "sent": {
      const device = target === null ? undefined : deviceName(target);
      if (device === undefined) return { tone: "success", text: t("appDispatched") };
      return {
        tone: "success",
        text: count > 1 ? t("downloadToDispatched", { device, count }) : t("dispatchedToDevice", { device }),
      };
    }
    case "uncertain":
      return { tone: "warning", text: t("dispatchDeliveryUncertain") };
  }
}

export function showCompleted({ hostId, taskId, fileName }: CompletedNotice): void {
  const now = Date.now();
  if (now - lastHaptic >= HAPTIC_GAP_MS) Haptics.notification("success");
  lastHaptic = now;
  if (untracked(() => hostId === session.hostId() && resultVisible(taskId))) return;
  toast.show({
    tone: "success",
    text: t("appDownloadDone", { name: fileName }),
    action: { label: t("appView"), onPress: () => void openTarget({ target: "task", hostId, taskId }) },
  });
}

/** 列表或这个任务的详情正显示着，完成的动画就是提示。 */
function resultVisible(taskId: string): boolean {
  const { route } = topOf(activeTab());
  return downloadsVisible() || (route?.name === "task" && route.taskId === taskId);
}

function deviceName(target: string): string | undefined {
  const snapshot = untracked(() => agent());
  if (snapshot === null) return undefined;
  const targets = buildRemoteTargets(snapshot.cloudDevices, snapshot.linkedDevices, { cloud: true, local: true });
  return resolveTargetValue(target, targets)?.name;
}
