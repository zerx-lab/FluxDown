// 设置与偏好写入失败的出口。写入先在界面生效、再落盘，调用处不等结果；
// 失败时值已恢复原样，`shell` 读到这里的错误后提示一次并清空。
import { signal } from "nsh";

export const saveFailure = signal<Error | null>(null);

export function reportSaveFailure(error: unknown): void {
  saveFailure.set(error instanceof Error ? error : new Error(String(error)));
}
