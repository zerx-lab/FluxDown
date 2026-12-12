import { captureReceiptData, captureReceiptsOf, hasQuietCaptureReceipt, type CaptureReceipt } from "./capture-receipts";
import type { ApiResponse } from "./native-messaging";

export async function sendNmhBatch<T>(
  chunks: T[][],
  send: (chunk: T[]) => Promise<ApiResponse>,
  sendLegacy: () => Promise<ApiResponse>,
): Promise<ApiResponse> {
  const receipts: CaptureReceipt[] = [];
  let sentItems = 0;
  let acceptedItems = 0;
  let quiet = true;
  let deliveryUncertain: true | undefined;
  for (let sentChunks = 0; sentChunks < chunks.length; sentChunks++) {
    const chunk = chunks[sentChunks];
    const result = await send(chunk);
    deliveryUncertain ||= result.deliveryUncertain;
    for (const receipt of captureReceiptsOf(result.data)) {
      if (receipt.itemIndex < chunk.length) {
        receipts.push({ id: receipt.id, itemIndex: sentItems + receipt.itemIndex });
      }
    }
    if (!result.success) {
      const receipt = result.captureReceipt;
      const accepted = acceptedItems + (receipt?.accepted ?? 0);
      // Once any part may have been admitted, never replay the whole batch.
      const partial = sentChunks > 0 || accepted > 0 || receipts.length > 0 || result.unsafeToReplay;
      if (!partial && !result.deliveryUncertain && !result.deliveryNotSent && !receipt && (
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
    acceptedBatchItems: acceptedItems,
    message: `${acceptedItems} items sent`,
    data: captureReceiptData(receipts, quiet),
  };
}
