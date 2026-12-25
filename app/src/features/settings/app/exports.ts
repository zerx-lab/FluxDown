// 完成后复制的进行情况（CONTRACT §3.5）。外壳只在界面就绪和有变化时发来全量，所以启动时就要开始听。
import { signal } from "nsh";
import { type ExportItem, onHost } from "../../../bridge";
import { fmt, t } from "../../../i18n";
import { onAndroid } from "./device";

const items = signal<readonly ExportItem[]>([]);

/** 含已复制的；任务记录被清理后，没复制完或失败的仍在。 */
export const exportItems = (): readonly ExportItem[] => items();

/** 复制进展的一句话；失败时为 undefined，原因在 `text`。 */
export function exportStateText(item: ExportItem): string | undefined {
  switch (item.state) {
    case "waiting":
      return t("appCopyWaiting");
    case "copying": {
      const copied = fmt.bytes(item.copied);
      return item.total > 0
        ? t("appCopyCopying", { copied, total: fmt.bytes(item.total) })
        : t("appCopyCopyingUnknown", { copied });
    }
    case "done":
      return t(item.sourceKept === true ? "appCopyDoneKept" : "appCopyDone");
    case "failed":
      return undefined;
  }
}

export function followExports(): void {
  if (onAndroid) onHost("export.changed", (next) => items.set(next.items));
}
