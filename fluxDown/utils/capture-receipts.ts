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

/** The desktop agent owns quiet receipts; avoid a second browser notification. */
export function hasQuietCaptureReceipt(data: unknown): boolean {
  return data !== null && typeof data === "object" && "quiet" in data && data.quiet === true;
}

export function captureReceiptData(captureReceipts: CaptureReceipt[], quiet = false) {
  const receipts = captureReceipts.length > 0
    ? { captureReceipts, transactionIds: captureReceipts.map(({ id }) => id) }
    : undefined;
  return quiet ? { ...receipts, quiet: true } : receipts;
}
