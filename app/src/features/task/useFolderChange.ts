// 换保存目录：概览里的「保存目录」一行与失败横幅共用，从哪里点结果都一样。
import { untracked } from "nsh";
import type { TaskEditSnapshot } from "../../shared/protocol";
import { type FolderPicker, useFolderPicker, usePageHost } from "../../shell";
import { useSaving } from "./editing";
import { retryIfFailed, startOver } from "./fields";
import { useTaskScope } from "./scope";

export interface FolderChange {
  /** 交给 `FolderSheet`。 */
  picker: FolderPicker;
  open: () => void;
  busy: () => boolean;
  /** 没有换成的原因。 */
  error: () => string | null;
}

/** 在组件体内调用。 */
export function useFolderChange(taskId: () => string): FolderChange {
  const host = usePageHost();
  const { editable } = useTaskScope();
  const saving = useSaving({ taskId, what: "saveDir" });
  /** 打开目录选择器时的属性：选目录要花些时间，期间别处可能已经改过。 */
  let opened: TaskEditSnapshot | null = null;

  const move = async (saveDir: string) => {
    const id = untracked(taskId);
    let restarted = false;
    const changed = await saving.run(async () => {
      const failure = await editable.save({ saveDir }, opened);
      // 下到一半的文件还在拔出的卡里，搬不过来。
      restarted = failure?.sourceMissing === true && (await startOver(host, id, saveDir));
      return restarted ? null : failure;
    });
    if (changed && !restarted) await retryIfFailed(host, id);
  };
  const picker = useFolderPicker({
    value: () => host.data.task(taskId())?.saveDir ?? "",
    onPick: (path) => void move(path),
  });

  return {
    picker,
    open: () => {
      opened = editable.snapshot();
      picker.open();
    },
    busy: () => picker.busy() || saving.busy(),
    error: () => picker.error() ?? saving.failure()?.reason ?? null,
  };
}
