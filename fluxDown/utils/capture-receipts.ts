import type { ApiResponse } from "./native-messaging";

export interface CaptureReceipt {
  id: string;
  itemIndex: number;
}

/** Wire receipts are positional; aggregated receipts preserve their original input indexes. */
export function captureReceiptsOf(data: unknown): CaptureReceipt[] {
  if (!data || typeof data !== "object") return [];
  if ("captureReceipts" in data && Array.isArray(data.captureReceipts)) {
    return data.captureReceipts.filter((entry): entry is CaptureReceipt =>
      entry && typeof entry.id === "string" && entry.id.length > 0 &&
      Number.isSafeInteger(entry.itemIndex) && entry.itemIndex >= 0,
    );
  }
  if (!("transactionIds" in data) || !Array.isArray(data.transactionIds)) return [];
  return data.transactionIds.flatMap((id, itemIndex) =>
    typeof id === "string" && id.length > 0 ? [{ id, itemIndex }] : [],
  );
}

const countKeys = ["dispatchedCount", "failedCount", "uncertainCount", "pendingCount"] as const;

export type DeliveryCounts = Partial<Record<(typeof countKeys)[number], number>>;

function captureDeliveryCounts(data: unknown): DeliveryCounts {
  const counts: DeliveryCounts = {};
  if (!data || typeof data !== "object") return counts;
  for (const key of countKeys) {
    const value = (data as Record<string, unknown>)[key];
    if (typeof value === "number" && Number.isSafeInteger(value) && value >= 0) counts[key] = value;
  }
  return counts;
}

/** The desktop agent owns quiet receipts; avoid a second browser notification. */
export function hasQuietCaptureReceipt(data: unknown): boolean {
  return data !== null && typeof data === "object" && "quiet" in data && data.quiet === true;
}

function captureResultCounts({ data, captureReceipt }: ApiResponse): DeliveryCounts {
  const counts = captureDeliveryCounts(data);
  if (captureReceipt) {
    counts.dispatchedCount ??= captureReceipt.createdCount;
    // Wire counts separate rejections from unsent URLs. The merged UI count includes both.
    if (data === captureReceipt) {
      counts.failedCount = (counts.failedCount ?? captureReceipt.rejected) + captureReceipt.unattempted;
    } else {
      counts.failedCount ??= captureReceipt.rejected + captureReceipt.unattempted;
    }
    counts.uncertainCount ??= captureReceipt.unknown;
  }
  return counts;
}

export function captureOutcomeCounts(response: ApiResponse): DeliveryCounts {
  const counts = captureResultCounts(response);
  counts.pendingCount ??= captureReceiptsOf(response.data).length;
  return counts;
}

export function captureAcceptedCount(response: ApiResponse, length: number, counts: DeliveryCounts): number {
  return response.acceptedBatchItems ?? response.captureReceipt?.accepted ?? (response.success
    ? Math.max(0, length - (counts.failedCount ?? 0) - (counts.uncertainCount ?? 0))
    : Math.min(length, (counts.dispatchedCount ?? 0) + (counts.pendingCount ?? 0)));
}

/** Merge admissions without losing an item's original index, including terminal nulls. */
export class CaptureReceiptBatch {
  private transactionIds?: (string | null)[];
  private taskIds?: (string | null)[];
  private counts: DeliveryCounts = {};

  accepted = 0;
  skipped = 0;
  hasAdmissions = false;

  constructor(private readonly size: number) {}

  add(response: ApiResponse, length: number, indexOf: (index: number) => number): void {
    const { data } = response;
    const counts = captureResultCounts(response);
    const receipts = captureReceiptsOf(data);
    let legacyPendingCount = 0;
    if (receipts.length || (data && typeof data === "object" &&
        "transactionIds" in data && Array.isArray(data.transactionIds))) {
      const ids = this.transactionIds ??= Array(this.size).fill(null);
      for (const { id, itemIndex } of receipts) {
        if (itemIndex >= length) continue;
        ids[indexOf(itemIndex)] = id;
        legacyPendingCount++;
      }
    }
    if (data && typeof data === "object") {
      const tasks = "taskIds" in data && Array.isArray(data.taskIds) ? data.taskIds
        : "taskId" in data && typeof data.taskId === "string" ? [data.taskId] : undefined;
      // Quiet receipts return a compact list of created tasks, without item positions.
      if (tasks && (!response.captureReceipt || tasks.length === length)) {
        const ids = this.taskIds ??= Array(this.size).fill(null);
        for (let i = 0; i < Math.min(length, tasks.length); i++) {
          if (typeof tasks[i] === "string") ids[indexOf(i)] = tasks[i];
        }
      }
    }
    if (length === 1 && response.taskId) {
      const ids = this.taskIds ??= Array(this.size).fill(null);
      ids[indexOf(0)] ??= response.taskId;
    }
    // Legacy replies expose pending confirmations only as positional receipts.
    if (counts.pendingCount === undefined && legacyPendingCount) counts.pendingCount = legacyPendingCount;
    const accepted = captureAcceptedCount(response, length, counts);
    this.accepted += accepted;
    this.skipped += response.skippedBatchItems ?? response.captureReceipt?.unattempted ??
      (response.deliveryNotSent ? length : 0);
    this.hasAdmissions ||= accepted > 0 || legacyPendingCount > 0;
    if (!response.success) {
      if (response.deliveryUncertain) {
        counts.uncertainCount ??= Math.max(0, length - accepted - (counts.failedCount ?? 0));
      } else {
        counts.failedCount ??= Math.max(0, length - accepted - (counts.uncertainCount ?? 0));
      }
    }
    this.addCounts(counts);
  }

  addSkipped(skipped: number): void {
    if (!skipped) return;
    this.skipped += skipped;
    this.addCounts({ failedCount: skipped });
  }

  private addCounts(counts: DeliveryCounts): void {
    for (const key of countKeys) {
      const value = counts[key];
      if (value !== undefined) this.counts[key] = (this.counts[key] ?? 0) + value;
    }
  }

  data(quiet: boolean) {
    const { transactionIds, taskIds, counts } = this;
    if (!quiet && !transactionIds && !taskIds && !Object.keys(counts).length) return undefined;
    const captureReceipts = transactionIds?.flatMap((id, itemIndex) => id === null ? [] : [{ id, itemIndex }]);
    return {
      ...(transactionIds ? { transactionIds, captureReceipts } : {}),
      ...(taskIds ? { taskIds } : {}),
      ...(quiet ? { quiet: true } : {}),
      ...counts,
    };
  }
}
