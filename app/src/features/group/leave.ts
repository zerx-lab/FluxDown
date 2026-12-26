// 组页什么时候自己离开：换了主机，或这个组是在这里删的。别处删除的留在原页说明。
import type { Accessor } from "nsh";
import { effect, signal, untracked } from "nsh";
import { useClosePage, usePageState } from "../../shell";
import { session } from "../../store";

/** 这台设备上正在删或已经删掉的组，键含主机。推送可能比答复先到，所以发出请求时就记下。 */
const deletions = signal<ReadonlyMap<string, "deleting" | "deleted">>(new Map());

const keyOf = (groupId: string): string => `${session.hostId()}\n${groupId}`;

export const deletingGroup = (groupId: string): boolean => deletions().has(keyOf(groupId));

function mark(key: string, state: "deleting" | "deleted" | null): void {
  const next = new Map(deletions());
  if (state === null) next.delete(key);
  else next.set(key, state);
  deletions.set(next);
}

export async function deleteGroup(groupId: string, deleteFiles: boolean): Promise<void> {
  const key = keyOf(groupId);
  mark(key, "deleting");
  try {
    await session.rpc.daemon.group.delete({ groupId, deleteFiles });
  } catch (error) {
    mark(key, null);
    throw error;
  }
  mark(key, "deleted");
}

/** 在组页的组件体内调用；返回这一页是否正要离开。 */
export function useLeaveGroup(groupId: () => string): Accessor<boolean> {
  const hostId = usePageState("host", () => untracked(() => session.hostId()));
  const closePage = useClosePage();
  const leaving = () => session.hostId() !== hostId() || deletions().get(keyOf(groupId())) === "deleted";
  effect(() => {
    if (leaving()) untracked(closePage);
  });
  return leaving;
}
