import { CaptureReceiptBatch, hasQuietCaptureReceipt } from "./capture-receipts";
import type { ApiResponse } from "./native-messaging";

export async function sendNmhBatch<T>(
  chunks: T[][],
  send: (chunk: T[]) => Promise<ApiResponse>,
  sendLegacy: () => Promise<ApiResponse>,
): Promise<ApiResponse> {
  const total = chunks.reduce((count, chunk) => count + chunk.length, 0);
  const receipts = new CaptureReceiptBatch(total);
  let sentItems = 0;
  let quiet = true;
  let deliveryUncertain: true | undefined;
  for (let sentChunks = 0; sentChunks < chunks.length; sentChunks++) {
    const chunk = chunks[sentChunks];
    const result = await send(chunk);
    deliveryUncertain ||= result.deliveryUncertain;
    receipts.add(result, chunk.length, (index) => sentItems + index);
    const quietChunk = hasQuietCaptureReceipt(result.data);
    if (!result.success) {
      const receipt = result.captureReceipt;
      // A submitted prefix or evidence of admission rules out replaying the whole batch.
      const partial = sentChunks > 0 || receipts.hasAdmissions || result.unsafeToReplay;
      if (!partial && !deliveryUncertain && !result.deliveryNotSent && !receipt && (
        result.message === "unknown action" || result.message === "unknown action: batch_download"
      )) {
        return sendLegacy();
      }
      receipts.addSkipped(total - sentItems - chunk.length);
      return {
        ...result,
        deliveryNotSent: partial ? undefined : result.deliveryNotSent,
        deliveryUncertain,
        unsafeToReplay: partial ? true : undefined,
        acceptedBatchItems: receipts.accepted || undefined,
        skippedBatchItems: receipts.skipped || undefined,
        message: sentChunks > 0 && !receipt
          ? `partial batch: ${sentChunks}/${chunks.length} chunks sent, then: ${result.message}`
          : result.message,
        data: receipts.data(quietChunk),
      };
    }
    sentItems += chunk.length;
    quiet &&= quietChunk;
  }
  return {
    success: true,
    ...(deliveryUncertain ? { deliveryUncertain } : {}),
    acceptedBatchItems: receipts.accepted,
    skippedBatchItems: receipts.skipped || undefined,
    message: `${receipts.accepted} items sent`,
    data: receipts.data(quiet),
  };
}
