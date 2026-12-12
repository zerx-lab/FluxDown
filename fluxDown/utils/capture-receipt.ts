/** Agent receipts are acknowledgments, not transport errors to retry. */
export interface CaptureDeliveryIssues {
  failedCount: number;
  uncertainCount: number;
  pendingCount: number;
}

function count(value: unknown): number {
  return typeof value === "number" && Number.isSafeInteger(value) && value > 0 ? value : 0;
}

export function captureDeliveryIssues(data: unknown): CaptureDeliveryIssues {
  if (!data || typeof data !== "object") return { failedCount: 0, uncertainCount: 0, pendingCount: 0 };
  return {
    failedCount: count("failedCount" in data ? data.failedCount : undefined),
    uncertainCount: count("uncertainCount" in data ? data.uncertainCount : undefined),
    pendingCount: count("pendingCount" in data ? data.pendingCount : undefined),
  };
}

export class CaptureReceipt {
  private readonly transactionIds: string[] = [];
  private readonly taskIds: string[] = [];
  private dispatchedCount = 0;
  private failedCount = 0;
  private uncertainCount = 0;
  private pendingCount = 0;

  add(data: unknown): void {
    if (!data || typeof data !== "object") return;
    if ("transactionIds" in data) collectIds(this.transactionIds, data.transactionIds);
    if ("taskIds" in data) collectIds(this.taskIds, data.taskIds);
    else if ("taskId" in data && typeof data.taskId === "string") this.taskIds.push(data.taskId);
    this.dispatchedCount += count("dispatchedCount" in data ? data.dispatchedCount : undefined);
    const issues = captureDeliveryIssues(data);
    this.failedCount += issues.failedCount;
    this.uncertainCount += issues.uncertainCount;
    this.pendingCount += issues.pendingCount;
  }

  data() {
    const { transactionIds, taskIds, dispatchedCount, failedCount, uncertainCount, pendingCount } = this;
    return transactionIds.length || taskIds.length || dispatchedCount || failedCount || uncertainCount || pendingCount
      ? { transactionIds, taskIds, dispatchedCount, failedCount, uncertainCount, ...(pendingCount > 0 && { pendingCount }) }
      : undefined;
  }
}

function collectIds(out: string[], value: unknown): void {
  if (Array.isArray(value)) for (const id of value) if (typeof id === "string") out.push(id);
}
