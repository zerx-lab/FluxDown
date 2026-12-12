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
  sendUrlChunk(urls: string[], referrer: string | undefined, tabId: number | undefined, target: Target): Promise<SendResult>;
}

type BatchIssue = Pick<SendResult, "deliveryUncertain" | "warning">;

function recordIssue(issue: BatchIssue, { deliveryUncertain, warning }: SendResult): void {
  if (deliveryUncertain && !issue.deliveryUncertain) {
    issue.deliveryUncertain = true;
    // Without a specific uncertainty warning, let the UI show its uncertainty fallback.
    issue.warning = warning;
  } else if (deliveryUncertain === issue.deliveryUncertain && warning) {
    issue.warning ??= warning;
  }
}

function withIssue(result: SendResult, issue: BatchIssue): SendResult {
  // A confirmed rejection must not inherit a previous chunk's pending confirmation toast.
  if (!result.success && !issue.deliveryUncertain) return result;
  const summary = { ...result, ...issue };
  if (summary.warning === undefined) delete summary.warning;
  return summary;
}

export function createManualBatches({ chooseTarget, sendCandidate, sendResources, sendUrlChunk }: BatchDispatch) {
  return {
    async downloadSelection(tabId: number, candidates: CandidateSelection[], resourceIds: string[]): Promise<SendResult> {
      if (candidates.length === 0 && resourceIds.length === 0) return { success: true };
      const target = await chooseTarget();
      if (target === null) return CANCELLED_SELECTION;

      let failure: SendResult | undefined;
      const issue: BatchIssue = {};
      for (const { candidateId, variantId } of candidates) {
        const result = await sendCandidate(tabId, candidateId, variantId, target);
        recordIssue(issue, result);
        if (!result.success) failure ??= result;
      }
      if (resourceIds.length > 0) {
        const result = await sendResources(tabId, resourceIds, target);
        recordIssue(issue, result);
        if (!result.success) failure ??= result;
      }
      return withIssue(failure ?? { success: true }, issue);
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
      const issue: BatchIssue = {};
      for (let i = 0; i < uniqueUrls.length; i += BATCH_LIMIT) {
        result = await sendUrlChunk(uniqueUrls.slice(i, i + BATCH_LIMIT), referrer, tabId, target);
        recordIssue(issue, result);
        if (!result.success) break;
      }
      return withIssue(result, issue);
    },
  };
}
