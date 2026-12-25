// 任务自己的开关：拨动后立即显示新值，再逐个写到主机；没有写成时恢复原值并提示原因。
import { signal, untracked } from "nsh";
import { reasonOf, toast } from "../../../shell";
import { hosts, session, type SessionRpc } from "../../../store";
import type { RowToggle } from "../../../ui";

/** 主机接受后、新值推到之前，界面继续显示它的时间。 */
const CONFIRM_MS = 2000;

/**
 * 给 `Row` 的 `toggle`，在组件体内调用。`stored` 是主机上的值。
 * `write` 可能排在前一次之后才执行，那时组件也许已经卸载，不要在里面读 `props`。
 */
export function createTaskSwitch(
  stored: () => boolean,
  write: (calls: SessionRpc["daemon"]["task"], next: boolean) => Promise<unknown>,
): RowToggle {
  /** 最近一次拨动；主机的数据跟上或没有写成之后为 `null`。 */
  const edit = signal<{ next: boolean } | null>(null);
  let tail: Promise<void> = Promise.resolve();

  return {
    get checked() {
      return edit()?.next ?? stored();
    },
    onChange(next) {
      // 排队期间可能换主机，写给拨动时的那一台。
      const { hostId, rpc } = untracked(() => session.current());
      const mine = { next };
      const isLast = () => untracked(edit) === mine;
      edit.set(mine);
      tail = tail.then(async () => {
        // 排队时又拨过，只写最后一次。
        if (!isLast()) return;
        try {
          await write(rpc.daemon.task, next);
          setTimeout(() => {
            if (isLast()) edit.set(null);
          }, CONFIRM_MS);
        } catch (error) {
          // 等答复时又拨过，这次的结果不再有意义。
          if (!isLast()) return;
          edit.set(null);
          toast.show({ text: reasonOf(error, untracked(() => hosts.name(hostId))), tone: "error" });
        }
      });
    },
  };
}
