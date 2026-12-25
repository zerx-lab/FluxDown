// 任务存在本机的存储卡上时，失败后先看卡还能不能用：卡拔出后引擎报的错误码不固定，
// 读起来可能像断网，也可能像没有权限。外壳没有插拔事件，每次失败、每次回到这一页都重新检查。
import type { Accessor } from "nsh";
import { computed, effect, signal } from "nsh";
import { type DirectoryCheck, LOCAL_HOST_ID, native } from "../../bridge";
import { usePageActive, usePageHost } from "../../shell";

/** `missing` 也包括插着但没有响应的卡；`readOnly` 插着但写不进去；`locked` 还没有允许应用访问。 */
export type CardState = "checking" | "ok" | "missing" | "readOnly" | "full" | "locked";

/** 外壳靠写一个小文件判断能不能写。剩得比这还少时写不进去，是卡满了，不是卡有问题。 */
const FULL_BYTES = 1024 * 1024;

function stateOf({ writable, needsAccess, freeBytes }: DirectoryCheck): CardState {
  if (writable) return "ok";
  if (needsAccess) return "locked";
  return freeBytes !== null && freeBytes < FULL_BYTES ? "full" : "readOnly";
}

/** 与外壳 `removableVolumeRoot` 是同一规则；iOS 没有这样的目录。 */
const onCard = (path: string): boolean => /^\/storage\/(?!(?:emulated|self)(?:\/|$))[^/]/.test(path);

/** 在组件体内调用；`message` 是任务此刻的失败原因。其他主机的任务、不在存储卡上的任务总是 `ok`，不检查。 */
export function useCard(taskId: () => string, message: () => string): Accessor<CardState> {
  const host = usePageHost();
  const active = usePageActive();
  const state = signal<CardState>("checking");
  const dir = computed(() => {
    const saveDir = host.hostId === LOCAL_HOST_ID ? (host.data.task(taskId())?.saveDir ?? "") : "";
    return onCard(saveDir) ? saveDir : null;
  });
  let checked = "";
  effect(() => {
    const path = dir();
    const failure = `${path}\n${message()}`;
    if (path === null || !active()) return;
    // 回到同一次失败时，检查完之前先留着上次的结论，免得画面闪动。
    if (failure !== checked) state.set("checking");
    checked = failure;
    let current = true;
    const settle = (next: CardState) => {
      if (current) state.set(next);
    };
    native.files.checkDirectory({ path }).then(
      (check) => settle(stateOf(check)),
      () => settle("missing"),
    );
    return () => {
      current = false;
    };
  });
  return () => (dir() === null ? "ok" : state());
}
