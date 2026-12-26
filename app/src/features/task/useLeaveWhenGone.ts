// 任务页什么时候自己离开：任务被删除时说明一句；重新下载后换到接手的任务；
// 换了主机直接离开，那台主机上编号相同的任务不是它。
import { batch, effect, untracked } from "nsh";
import { t } from "../../i18n";
import { router, toast, useClosePage, usePageState } from "../../shell";
import { session, task } from "../../store";
import { replacementOf } from "../downloads/actions";
import { noticeName } from "./rules";

/** 详情与叠在上面的日志一起换。 */
function follow(from: string, to: string): void {
  batch(() => {
    for (const name of ["task", "taskLog"] as const) router.replace({ name, taskId: from }, { name, taskId: to });
  });
}

/** 在 `HostScoped` 之外调用，换主机后还要在。`silent`：叠在任务详情上的页面，由下面的详情页说明。 */
export function useLeaveWhenGone(taskId: () => string, silent = false): void {
  const hostId = untracked(usePageState("host", () => untracked(() => session.hostId())));
  const closePage = useClosePage();
  let name = "";
  effect(() => {
    const id = taskId();
    const sameHost = session.hostId() === hostId;
    const replacement = sameHost ? replacementOf(id) : undefined;
    // 答复可能先于新任务的推送：等它到了再换，否则新页面会以为任务已经不在了。
    if (typeof replacement === "string" && task(replacement) !== undefined) {
      untracked(() => follow(id, replacement));
      return;
    }
    const dto = sameHost ? task(id) : undefined;
    if (dto !== undefined) {
      name = dto.fileName;
      return;
    }
    // 正在重新下载：主机先删掉原来的任务，再建新的。
    if (replacement !== undefined) return;
    // 数据没有到齐时不能断定已删除。
    if (sameHost && session.phase() !== "ready") return;
    untracked(() => {
      closePage();
      if (sameHost && !silent) toast.show({ text: name === "" ? t("mobileTaskGone") : t("appTaskRemoved", { name: noticeName(name) }) });
    });
  });
}
