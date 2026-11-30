import { useEffect, useState, type ReactNode } from "react";
import { Check, ChevronLeft, ChevronRight, Info, type LucideIcon } from "lucide-react";
import type { AccountMessages } from "@/i18n/messages/account";

/** 推介分区的提示条(活动关闭 / 不参与返利)。 */
export function Notice({ children }: { children: ReactNode }) {
  return (
    <p className="flex items-start gap-2.5 border border-line bg-elev px-4 py-3 text-[13px] leading-relaxed text-muted">
      <Info size={15} className="mt-0.5 shrink-0 text-warn" aria-hidden />
      <span className="min-w-0">{children}</span>
    </p>
  );
}

/** 多页时才渲染:上一页 / 「第 x / y 页」/ 下一页。 */
export function Pager({
  page,
  pages,
  busy,
  onPage,
  labels,
}: {
  page: number;
  pages: number;
  busy: boolean;
  onPage: (page: number) => void;
  labels: AccountMessages["referral"]["pager"];
}) {
  if (pages <= 1) return null;
  return (
    <nav aria-label={labels.label} className="flex items-center justify-center gap-3">
      <button
        type="button"
        aria-label={labels.prev}
        disabled={busy || page <= 1}
        onClick={() => onPage(page - 1)}
        className="btn btn-secondary btn-sm w-9 px-0 disabled:opacity-50"
      >
        <ChevronLeft size={15} aria-hidden />
      </button>
      <span className="num font-mono text-[12.5px] text-muted" aria-live="polite">
        {labels.page(page, pages)}
      </span>
      <button
        type="button"
        aria-label={labels.next}
        disabled={busy || page >= pages}
        onClick={() => onPage(page + 1)}
        className="btn btn-secondary btn-sm w-9 px-0 disabled:opacity-50"
      >
        <ChevronRight size={15} aria-hidden />
      </button>
    </nav>
  );
}

/**
 * 复制按钮:成功 / 失败的反馈在按钮文字上停留 2 秒(`aria-live` 播报)。
 * Clipboard API 不可用(非安全上下文等)时显示失败,内容本身可手动选中复制。
 */
export function CopyButton({
  value,
  label,
  context,
  icon: Icon,
  copiedLabel,
  failedLabel,
}: {
  value: string;
  label: string;
  /** 读屏补充说明(如推荐码本身),区分同一列表里的多个按钮。 */
  context: string;
  icon: LucideIcon;
  copiedLabel: string;
  failedLabel: string;
}) {
  const [result, setResult] = useState<"idle" | "copied" | "failed">("idle");

  useEffect(() => {
    if (result === "idle") return;
    const id = window.setTimeout(() => setResult("idle"), 2000);
    return () => window.clearTimeout(id);
  }, [result]);

  function copy() {
    if (!navigator.clipboard) {
      setResult("failed");
      return;
    }
    navigator.clipboard.writeText(value).then(
      () => setResult("copied"),
      () => setResult("failed"),
    );
  }

  return (
    <button type="button" onClick={copy} className="btn btn-secondary btn-sm">
      {result === "copied" ? <Check size={13} className="text-ok" aria-hidden /> : <Icon size={13} aria-hidden />}
      <span aria-live="polite" className={result === "failed" ? "text-danger" : undefined}>
        {result === "copied" ? copiedLabel : result === "failed" ? failedLabel : label}
      </span>
      <span className="sr-only"> {context}</span>
    </button>
  );
}
