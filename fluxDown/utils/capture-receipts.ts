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

type DeliveryCounts = Partial<Record<(typeof countKeys)[number], number>>;

export function captureDeliveryCounts(data: unknown): DeliveryCounts {
  const counts: DeliveryCounts = {};
  if (!data || typeof data !== "object") return counts;
  for (const key of countKeys) {
    const value = (data as Record<string, unknown>)[key];
    if (typeof value === "number" && Number.isSafeInteger(value) && value >= 0) counts[key] = value;
  }
  return counts;
}

/** Merge admissions without losing an item's original index, including terminal nulls. */
export class CaptureReceiptBatch {
  private transactionIds?: (string | null)[];
  private taskIds?: (string | null)[];
  private counts: DeliveryCounts = {};

  constructor(private readonly size: number) {}

  add(data: unknown, length: number, indexOf: (index: number) => number): void {
    const counts = captureDeliveryCounts(data);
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
      if (tasks) {
        const ids = this.taskIds ??= Array(this.size).fill(null);
        for (let i = 0; i < Math.min(length, tasks.length); i++) {
          if (typeof tasks[i] === "string") ids[indexOf(i)] = tasks[i];
        }
      }
    }
    // Legacy replies expose pending confirmations only as positional receipts.
    if (counts.pendingCount === undefined && legacyPendingCount) counts.pendingCount = legacyPendingCount;
    this.addCounts(counts);
  }

  addCounts(counts: DeliveryCounts): void {
    for (const key of countKeys) {
      const value = counts[key];
      if (value !== undefined) this.counts[key] = (this.counts[key] ?? 0) + value;
    }
  }

  data() {
    const { transactionIds, taskIds, counts } = this;
    if (!transactionIds && !taskIds && !Object.keys(counts).length) return undefined;
    const captureReceipts = transactionIds?.flatMap((id, itemIndex) => id === null ? [] : [{ id, itemIndex }]);
    return {
      ...(transactionIds ? { transactionIds, captureReceipts } : {}),
      ...(taskIds ? { taskIds } : {}),
      ...counts,
    };
  }
}
