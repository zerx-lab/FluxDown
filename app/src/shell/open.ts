// 从通知、磁贴、提示里定位到一处内容；不在当前主机上时先切换过去。
import { untracked } from "nsh";
import type { OpenTarget } from "../bridge";
import { t } from "../i18n";
import { hosts, session } from "../store";
import { openFromOutside } from "./browser";
import { hostErrorText } from "./hostText";
import { router } from "./router";
import { UPDATE_PAGE } from "./routes";
import { expectSelection } from "./selections";
import { currentSheet, leaveSheet } from "./sheets";
import { showSwitchFailure } from "./switchHost";
import { toast } from "./toast";

let latest = 0;

/** 连续唤起时只认最后一次。 */
export async function openTarget(target: OpenTarget): Promise<void> {
  latest += 1;
  const request = latest;
  const isLatest = () => request === latest;
  expectSelection(target.target === "selection" ? target : null);
  const before = untracked(currentSheet);
  if ("hostId" in target && !(await reachHost(target.hostId, isLatest))) {
    if (isLatest()) expectSelection(null);
    return;
  }
  // 面板由 `watchSelections` 弹出。
  if (target.target === "selection") router.setTab("downloads");
  // 打开着的面板会盖住要看的内容；新建下载关闭时自动存草稿。
  // 换过去之后才弹出的不关：它是新主机在等用户答复，如配对请求。
  else leaveSheet(untracked(currentSheet) === before ? before : null, () => show(target));
}

async function reachHost(hostId: string, current: () => boolean): Promise<boolean> {
  if (untracked(() => hosts.get(hostId)) === undefined) {
    // 名册没取到时，不能说主机已被移除。
    const gone = untracked(() => hosts.loaded());
    toast.show(gone ? { tone: "warning", text: t("appHostGone") } : { tone: "error", text: t("localServiceActionFailed") });
    return false;
  }
  const result = await session.switchTo(hostId);
  if (!current()) return false;
  if (result === "failed") {
    const error = untracked(() => hosts.failure(hostId));
    showSwitchFailure(hostId, error === null ? t("webLoginUnreachable") : hostErrorText(hostId, error));
  }
  return result === "switched";
}

function show(target: Exclude<OpenTarget, { target: "selection" }>): void {
  switch (target.target) {
    case "task":
      router.open({ name: "task", taskId: target.taskId }, "downloads");
      break;
    case "downloads":
      router.showDownloads();
      break;
    case "export":
      router.open({ name: "settings", page: "export" }, "settings");
      break;
    case "update":
      router.open({ name: "settings", page: UPDATE_PAGE }, "settings");
      break;
    case "browser":
      openFromOutside(target.url);
      break;
  }
}
