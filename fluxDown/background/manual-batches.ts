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
    urls: string[], referrer: string | undefined, tabId: number | undefined, target: Target,
    remaining?: number, acceptedBefore?: number,
  ): Promise<SendResult>;
  formatWarning(counts: IssueCounts): string | undefined;
}

type IssueCounts = Required<Pick<SendResult, "failedCount" | "uncertainCount" | "pendingCount">>;

function batchOutcome(formatWarning: BatchDispatch["formatWarning"]) {
  const counts: IssueCounts = { failedCount: 0, uncertainCount: 0, pendingCount: 0 };
  let acknowledged = false;
  return {
    add(result: SendResult, size: number) {
      const pending = result.pendingCount ?? 0;
      const uncertain = result.uncertainCount || (result.deliveryUncertain
        ? Math.max(0, size - pending - (result.failedCount ?? 0))
        : 0);
      const failed = result.failedCount ?? (!result.success && !result.deliveryUncertain
        ? Math.max(0, size - pending - uncertain)
        : 0);
      counts.pendingCount += pending;
      counts.uncertainCount += uncertain;
      counts.failedCount += failed;
      acknowledged ||= result.success;
    },
    finish(result: SendResult, unsent = 0, showUnsentDetails = false): SendResult {
      // A stopped batch leaves its unattempted links undelivered too.
      counts.failedCount += unsent;
      const { failedCount, uncertainCount, pendingCount } = counts;
      if (!failedCount && !uncertainCount && !pendingCount) return result;
      let warning = acknowledged || pendingCount || uncertainCount ? formatWarning(counts) : result.warning;
      if (showUnsentDetails && warning && result.message && !warning.includes(result.message)) {
        warning = `${warning} ${result.message}`;
      }
      return {
        ...result,
        ...counts,
        ...(uncertainCount ? { deliveryUncertain: true } : {}),
        ...(warning ? { warning } : {}),
      };
    },
  };
}

export function createManualBatches({ chooseTarget, sendCandidate, sendResources, sendUrlChunk, formatWarning }: BatchDispatch) {
  return {
    async downloadSelection(tabId: number, candidates: CandidateSelection[], resourceIds: string[]): Promise<SendResult> {
      if (candidates.length === 0 && resourceIds.length === 0) return { success: true };
      const target = await chooseTarget();
      if (target === null) return CANCELLED_SELECTION;

      let failure: SendResult | undefined;
      const outcome = batchOutcome(formatWarning);
      for (const { candidateId, variantId } of candidates) {
        const result = await sendCandidate(tabId, candidateId, variantId, target);
        outcome.add(result, 1);
        if (!result.success) failure ??= result;
      }
      if (resourceIds.length > 0) {
        const result = await sendResources(tabId, resourceIds, target);
        outcome.add(result, resourceIds.length);
        if (!result.success) failure ??= result;
      }
      return outcome.finish(failure ?? { success: true });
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
      const outcome = batchOutcome(formatWarning);
      let accepted = 0;
      let skipped = 0;
      let result: SendResult = { success: true };
      for (let i = 0; i < uniqueUrls.length; i += BATCH_LIMIT) {
        const chunk = uniqueUrls.slice(i, i + BATCH_LIMIT);
        const remaining = uniqueUrls.length - i - chunk.length;
        result = await sendUrlChunk(chunk, referrer, tabId, target, remaining, accepted);
        outcome.add(result, chunk.length);
        accepted += result.acceptedBatchItems ?? (result.success ? chunk.length : 0);
        skipped += result.skippedBatchItems ?? 0;
        if (!result.success) {
          skipped += remaining;
          return outcome.finish({
            ...result,
            acceptedBatchItems: accepted || undefined,
            skippedBatchItems: skipped || undefined,
          }, remaining, skipped > 0);
        }
      }
      return outcome.finish({
        ...result,
        acceptedBatchItems: accepted,
        ...(skipped ? { skippedBatchItems: skipped } : {}),
      });
    },
  };
}
