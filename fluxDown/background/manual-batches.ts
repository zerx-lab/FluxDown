import type { DispatchTarget } from "@/utils/download-dispatch";
import type { CandidateSelection, SendChannel, SendResult } from "./protocol";

export const CANCELLED_SELECTION = { success: false, cancelled: true } as const satisfies SendResult;

/** 单次 batch_download 条数上限（与桌面端 MAX_BATCH_ITEMS 对齐）。 */
const BATCH_LIMIT = 1000;

type Target = DispatchTarget | undefined;

interface BatchDispatch {
  chooseTarget(channel?: SendChannel): Promise<Target | null>;
  sendCandidate(tabId: number, candidateId: string, variantId: string | undefined, target: Target): Promise<SendResult>;
  sendResources(tabId: number, resourceIds: string[], target: Target): Promise<SendResult>;
  sendUrlChunk(
    urls: string[],
    referrer: string | undefined,
    tabId: number | undefined,
    target: Target,
    remaining?: number,
    acceptedBefore?: number,
  ): Promise<SendResult>;
}

export function createManualBatches({ chooseTarget, sendCandidate, sendResources, sendUrlChunk }: BatchDispatch) {
  return {
    async downloadSelection(tabId: number, candidates: CandidateSelection[], resourceIds: string[]): Promise<SendResult> {
      if (candidates.length === 0 && resourceIds.length === 0) return { success: true };
      const target = await chooseTarget();
      if (target === null) return CANCELLED_SELECTION;

      let failure: SendResult | undefined;
      let deliveryUncertain: true | undefined;
      for (const { candidateId, variantId } of candidates) {
        const result = await sendCandidate(tabId, candidateId, variantId, target);
        deliveryUncertain ||= result.deliveryUncertain;
        if (!result.success) failure ??= result;
      }
      if (resourceIds.length > 0) {
        const result = await sendResources(tabId, resourceIds, target);
        deliveryUncertain ||= result.deliveryUncertain;
        if (!result.success) failure ??= result;
      }
      const result = failure ?? { success: true };
      return deliveryUncertain ? { ...result, deliveryUncertain } : result;
    },

    async downloadManualUrls(
      urls: string[],
      referrer: string | undefined,
      tabId: number | undefined,
      channel?: SendChannel,
    ): Promise<SendResult> {
      const uniqueUrls = [...new Set(urls.map((url) => url.trim()).filter(Boolean))];
      if (uniqueUrls.length === 0) return { success: false, message: "No items" };
      const target = await chooseTarget(channel);
      if (target === null) return CANCELLED_SELECTION;

      if (uniqueUrls.length <= BATCH_LIMIT) return sendUrlChunk(uniqueUrls, referrer, tabId, target);
      let result: SendResult = { success: true };
      let accepted = 0;
      let deliveryUncertain: true | undefined;
      for (let i = 0; i < uniqueUrls.length; i += BATCH_LIMIT) {
        const end = Math.min(i + BATCH_LIMIT, uniqueUrls.length);
        result = await sendUrlChunk(uniqueUrls.slice(i, end), referrer, tabId, target, uniqueUrls.length - end, accepted);
        deliveryUncertain ||= result.deliveryUncertain;
        if (!result.success) return deliveryUncertain ? { ...result, deliveryUncertain } : result;
        accepted += result.acceptedBatchItems ?? end - i;
      }
      return { ...result, acceptedBatchItems: accepted, ...(deliveryUncertain ? { deliveryUncertain } : {}) };
    },
  };
}
