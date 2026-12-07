import { captureReceiptData, captureReceiptsOf, type CaptureReceipt } from "./capture-receipts";
import type { ApiResponse } from "./native-messaging";

export async function sendNmhBatch<T>(
  chunks: T[][],
  send: (chunk: T[]) => Promise<ApiResponse>,
  sendLegacy: () => Promise<ApiResponse>,
): Promise<ApiResponse> {
  const receipts: CaptureReceipt[] = [];
  let sentItems = 0;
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
      // Once any part was admitted, falling back with the whole batch would replay it.
      if (sentChunks > 0 || receipts.length > 0) {
        return {
          ...result,
          deliveryNotSent: undefined,
          ...(deliveryUncertain ? { deliveryUncertain } : {}),
          message: `partial batch: ${sentChunks}/${chunks.length} chunks sent, then: ${result.message}`,
          data: captureReceiptData(receipts),
        };
      }
      if (!result.deliveryUncertain && !result.deliveryNotSent && (
        result.message === "unknown action" || result.message === "unknown action: batch_download"
      )) {
        return sendLegacy();
      }
      return result;
    }
    sentItems += chunk.length;
  }
  return {
    success: true,
    ...(deliveryUncertain ? { deliveryUncertain } : {}),
    message: `${sentItems} items sent`,
    data: captureReceiptData(receipts),
  };
}
