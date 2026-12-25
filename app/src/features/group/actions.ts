// 任务组的整组动作与统计。
import { untracked } from "nsh";
import { native } from "../../bridge";
import { t } from "../../i18n";
import type { DownloadTaskView, TaskState } from "../../shared/downloads";
import { isBrowserOnlyUrl } from "../../shared/downloads";
import type { TaskDto } from "../../shared/protocol";
import { TASK_STATUS } from "../../shared/protocol";
import { reasonOf, toast } from "../../shell";
import { type GroupSummary, groupTaskIds, hosts, session, task, taskView, transferIds } from "../../store";

/** 执行一个动作；失败时提示原因并返回 false，不拒绝。`host` 是请求发往的主机名；先等过确认的，要给出原来那台。 */
export async function attempt(action: () => Promise<unknown>, host: string = untracked(() => hosts.current().name)): Promise<boolean> {
  try {
    await action();
    return true;
  } catch (error) {
    toast.show({ text: reasonOf(error, host), tone: "error" });
    return false;
  }
}

export async function copyText(text: string): Promise<void> {
  if (await attempt(() => native.clipboard.write({ text }))) toast.show({ text: t("appGroupCopied") });
}

/** 可以自动重试的失败成员：表单提交与浏览器内存里的链接只能从浏览器重新发起。 */
export const canRetry = (member: Pick<TaskDto, "status" | "requestMethod" | "url">): boolean =>
  member.status === TASK_STATUS.error && member.requestMethod === "" && !isBrowserOnlyUrl(member.url);

export function retryableIds(groupId: string): string[] {
  const { data } = session.current();
  return groupTaskIds(groupId).filter((id) => {
    const member = data.peekTask(id);
    return member !== undefined && canRetry(member);
  });
}

/** 组内正在传输的成员的速度合计。 */
export function groupSpeed(groupId: string): number {
  let speed = 0;
  for (const id of transferIds()) {
    if (task(id)?.groupId === groupId) speed += taskView(id)?.speed ?? 0;
  }
  return speed;
}

/** 有没完成且大小未知的成员：字节合计缺了它们，不能当作整组的大小。 */
export function hasUnknownSize(groupId: string): boolean {
  const { data } = session.current();
  return groupTaskIds(groupId).some((id) => {
    const member = data.peekTask(id);
    return member !== undefined && member.status !== TASK_STATUS.completed && member.totalBytes <= 0;
  });
}

/** 0–1；整组大小未知时按完成的个数算。 */
export function groupProgress(summary: GroupSummary, sizeKnown: boolean): number {
  if (sizeKnown && summary.totalBytes > 0) return Math.min(1, Math.max(0, summary.downloaded / summary.totalBytes));
  return summary.total > 0 ? summary.completed / summary.total : 0;
}

/** 整组的状态：有一个在走就算在走；失败的个数另外写明。 */
export function groupState(summary: GroupSummary): TaskState {
  if (summary.downloading > 0) return "downloading";
  if (summary.pending > 0) return "pending";
  if (summary.paused > 0) return "paused";
  return summary.failed > 0 ? "failed" : "completed";
}

export const MEMBER_FILTERS = ["all", "unfinished", "failed"] as const;
export type MemberFilter = (typeof MEMBER_FILTERS)[number];

export function memberMatches(status: number, filter: MemberFilter): boolean {
  if (filter === "all") return true;
  return filter === "failed" ? status === TASK_STATUS.error : status !== TASK_STATUS.completed;
}

/** 流线的状态。 */
export function flowState(view: Pick<DownloadTaskView, "state">): "running" | "waiting" | "paused" | "failed" | "done" {
  switch (view.state) {
    case "downloading":
      return "running";
    case "pending":
      return "waiting";
    case "completed":
      return "done";
    default:
      return view.state;
  }
}
