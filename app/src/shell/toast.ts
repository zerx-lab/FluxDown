// 短提示：结果在别处或异步完成时用。同时一条，新的替换旧的。
import { signal, untracked } from "nsh";
import type { ToastContent } from "../ui";

export type ToastOptions = Omit<ToastContent, "id">;

let lastId = 0;
export const currentToast = signal<ToastContent | null>(null);

function newId(): number {
  lastId += 1;
  return lastId;
}

export const toast = {
  /** 显示 3 秒，最多一个动作。面板打开期间先不显示，关闭后再出现。 */
  show(options: ToastOptions): void {
    showToast(options);
  },

  /** 同 `show`。说的事已经处理时调用返回的函数收回；已经换成别的提示时不动。 */
  showRevocable(options: ToastOptions): () => void {
    const id = showToast(options);
    return () => {
      if (isToastShown(id)) dismissToast();
    };
  },
};

/** 同 `toast.show`，返回这一条的 id。给出显示着的那一条的 id 时原地改它的内容，重新计时，读屏不再念。 */
export function showToast(options: ToastOptions, id = newId()): number {
  currentToast.set({ ...options, id });
  return id;
}

export const isToastShown = (id: number): boolean => untracked(currentToast)?.id === id;

export function dismissToast(): void {
  currentToast.set(null);
}
