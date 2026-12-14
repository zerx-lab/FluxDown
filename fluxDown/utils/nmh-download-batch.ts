import { CaptureReceiptBatch, captureReceiptsOf } from "./capture-receipts";
import type { ApiResponse } from "./native-messaging";

export async function sendNmhBatch<T>(
  chunks: T[][],
  send: (chunk: T[]) => Promise<ApiResponse>,
  sendLegacy: () => Promise<ApiResponse>,
): Promise<ApiResponse> {
  const total = chunks.reduce((count, chunk) => count + chunk.length, 0);
  const receipts = new CaptureReceiptBatch(total);
  let sentItems = 0;
  let acceptedItems = 0;
  let quiet = true;
  let deliveryUncertain: true | undefined;
  for (let sentChunks = 0; sentChunks < chunks.length; sentChunks++) {
    const chunk = chunks[sentChunks];
    const result = await send(chunk);
    deliveryUncertain ||= result.deliveryUncertain;
    receipts.add(result.data, chunk.length, (index) => sentItems + index);
    if (!result.success) {
      // Once any part was admitted, falling back with the whole batch would replay it.
      if (sentChunks > 0 || captureReceiptsOf(result.data).some(({ itemIndex }) => itemIndex < chunk.length)) {
        receipts.addCounts({
          failedCount: total - sentItems - (result.deliveryUncertain ? chunk.length : 0),
          ...(result.deliveryUncertain ? { uncertainCount: chunk.length } : {}),
        });
        return {
          ...result,
          deliveryNotSent: undefined,
          ...(deliveryUncertain ? { deliveryUncertain } : {}),
          message: `partial batch: ${sentChunks}/${chunks.length} chunks sent, then: ${result.message}`,
          data: receipts.data(),
        };
      }
      if (!result.deliveryUncertain && !result.deliveryNotSent && (
        result.message === "unknown action" || result.message === "unknown action: batch_download"
      )) {
        return sendLegacy();
      }
      let skipped = result.deliveryNotSent ? chunk.length : receipt?.unattempted ?? 0;
      for (let i = sentChunks + 1; i < chunks.length; i++) skipped += chunks[i].length;
      if (!partial && !skipped) return result;
      return {
        ...result,
        deliveryNotSent: partial ? undefined : result.deliveryNotSent,
        ...(deliveryUncertain ? { deliveryUncertain } : {}),
        ...(partial ? { unsafeToReplay: true } : {}),
        acceptedBatchItems: accepted || undefined,
        skippedBatchItems: skipped || undefined,
        message: sentChunks > 0 && !receipt
          ? `partial batch: ${sentChunks}/${chunks.length} chunks sent, then: ${result.message}`
          : result.message,
        data: captureReceiptData(receipts, hasQuietCaptureReceipt(result.data)) ?? result.data,
      };
    }
    sentItems += chunk.length;
    acceptedItems += result.captureReceipt?.accepted ?? chunk.length;
    quiet &&= hasQuietCaptureReceipt(result.data);
  }
  return {
    success: true,
    ...(deliveryUncertain ? { deliveryUncertain } : {}),
    message: `${sentItems} items sent`,
    data: receipts.data(),
  };
}
