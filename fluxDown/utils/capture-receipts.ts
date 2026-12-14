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

export function captureReceiptData(captureReceipts: CaptureReceipt[]) {
  return captureReceipts.length > 0
    ? { captureReceipts, transactionIds: captureReceipts.map(({ id }) => id) }
    : undefined;
}
