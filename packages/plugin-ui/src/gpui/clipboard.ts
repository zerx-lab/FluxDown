// gpui 的剪贴板读取是同步的，NSH 是异步的：在指针按下、键盘按下和窗口聚焦时预取。
// 边界：读到的是最近一次预取时的内容；脚本在 init、定时器里读，或两次预取之间外部改了剪贴板，会拿到旧值。
import { Clipboard, host } from "nsh";

let cached = "";

export function prefetchClipboard(): void {
  Clipboard.readText().then(
    (value) => (cached = value),
    () => {},
  );
}

export const readClipboard = (): string | undefined => cached || undefined;

/** 写入走宿主：插件 iframe 可能没有剪贴板写权限。 */
export function writeClipboard(value: string): void {
  cached = value;
  host.post("fluxdown.copy", { text: value });
}
