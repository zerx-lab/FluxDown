import { expect, mock, test } from "bun:test";
import type { DispatchTarget } from "@/utils/download-dispatch";
import { createManualBatches } from "./manual-batches";
import type { SendResult } from "./protocol";

const remote = { remoteUrl: "https://named.example", remoteToken: "test-token", rejectRedirects: true };
const candidates = [{ candidateId: "video-a", variantId: "720p" }, { candidateId: "video-b" }];
const resourceIds = ["file-a", "file-b"];
const tabId = 42;
const referrer = "https://page.example/watch";
const links = Array.from({ length: 1001 }, (_, i) => `https://files.example/${i}.mp4`);
const sent: SendResult = { success: true, channel: "remote" };
const rejected: SendResult = { success: false, message: "server rejected", channel: "remote" };

type Target = DispatchTarget | undefined;

function setup(target: Target | null) {
  const chooseTarget = mock(async () => target);
  const sendCandidate = mock(async (_tab: number, _id: string, _variant: string | undefined, _target: Target) => sent);
  const sendResources = mock(async (_tab: number, _ids: string[], _target: Target) => sent);
  const sendUrlChunk = mock(async (
    _urls: string[], _referrer: string | undefined, _tab: number | undefined, _target: Target,
    _remaining?: number, _acceptedBefore?: number,
  ) => sent);
  return {
    actions: createManualBatches({
      chooseTarget, sendCandidate, sendResources, sendUrlChunk,
      formatWarning: ({ failedCount, uncertainCount, pendingCount }) =>
        `${failedCount} failed, ${uncertainCount} uncertain, ${pendingCount} pending`,
    }),
    chooseTarget, sendCandidate, sendResources, sendUrlChunk,
  };
}

test("a mixed resource selection keeps the chosen server and variants across every dispatch", async () => {
  const { actions, chooseTarget, sendCandidate, sendResources } = setup(remote);
  // A destination rejecting one item must not send that item or the rest to a different destination.
  sendCandidate.mockResolvedValueOnce(rejected);

  expect(await actions.downloadSelection(tabId, candidates, resourceIds))
    .toMatchObject({ ...rejected, failedCount: 1 });
  expect(chooseTarget).toHaveBeenCalledTimes(1);
  expect(sendCandidate.mock.calls).toEqual([
    [tabId, "video-a", "720p", remote],
    [tabId, "video-b", undefined, remote],
  ]);
  expect(sendResources.mock.calls).toEqual([[tabId, resourceIds, remote]]);
});

test("a mixed selection preserves uncertain resource delivery despite an earlier rejection", async () => {
  const { actions, sendCandidate, sendResources } = setup(remote);
  sendCandidate.mockResolvedValueOnce(rejected);
  sendResources.mockResolvedValueOnce({ ...sent, deliveryUncertain: true });

  expect(await actions.downloadSelection(tabId, candidates, resourceIds)).toMatchObject({
    ...rejected, failedCount: 1, uncertainCount: 2, deliveryUncertain: true,
  });
});

test("a mixed selection reports pending candidates and uncertain resources together", async () => {
  const { actions, sendCandidate, sendResources } = setup(remote);
  sendCandidate.mockResolvedValueOnce({ ...sent, pendingCount: 1 });
  sendResources.mockResolvedValueOnce({ ...sent, uncertainCount: 1 });

  expect(await actions.downloadSelection(tabId, candidates, resourceIds)).toMatchObject({
    pendingCount: 1, uncertainCount: 1, deliveryUncertain: true, warning: "0 failed, 1 uncertain, 1 pending",
  });
});

test("cancelling a mixed resource selection sends neither candidates nor files", async () => {
  const { actions, chooseTarget, sendCandidate, sendResources } = setup(null);

  expect(await actions.downloadSelection(tabId, candidates, resourceIds)).toEqual({ success: false, cancelled: true });
  expect(chooseTarget).toHaveBeenCalledTimes(1);
  expect(sendCandidate).not.toHaveBeenCalled();
  expect(sendResources).not.toHaveBeenCalled();
});

test("a link selection over the per-request cap keeps one destination and sends all links in order", async () => {
  const { actions, chooseTarget, sendUrlChunk } = setup(remote);

  expect(await actions.downloadManualUrls(links, referrer, tabId)).toEqual({ ...sent, acceptedBatchItems: links.length });
  expect(chooseTarget).toHaveBeenCalledTimes(1);
  expect(sendUrlChunk.mock.calls).toEqual([
    [links.slice(0, 1000), referrer, tabId, remote, 1, 0],
    [links.slice(1000), referrer, tabId, remote, 0, 1_000],
  ]);
});

test("a full queue rejecting link 1001 is not hidden by the first chunk's pending confirmations", async () => {
  const { actions, sendUrlChunk } = setup(remote);
  const full = { ...rejected, message: "queue_full" };
  sendUrlChunk.mockResolvedValueOnce({ ...sent, pendingCount: 1000 }).mockResolvedValueOnce(full);

  expect(await actions.downloadManualUrls(links, referrer, tabId)).toMatchObject({
    ...full, failedCount: 1, pendingCount: 1000, warning: "1 failed, 0 uncertain, 1000 pending",
  });
  expect(sendUrlChunk).toHaveBeenCalledTimes(2);
});

test("a pending resource does not hide an earlier candidate rejection", async () => {
  const { actions, sendCandidate, sendResources } = setup(remote);
  sendCandidate.mockResolvedValueOnce(rejected);
  sendResources.mockResolvedValueOnce({ ...sent, pendingCount: 2 });

  expect(await actions.downloadSelection(tabId, candidates, resourceIds)).toMatchObject({
    ...rejected, failedCount: 1, pendingCount: 2, warning: "1 failed, 0 uncertain, 2 pending",
  });
});

test("a later successful link chunk does not erase earlier delivery uncertainty", async () => {
  const { actions, sendUrlChunk } = setup(remote);
  sendUrlChunk.mockResolvedValueOnce({ ...sent, deliveryUncertain: true });

  expect(await actions.downloadManualUrls(links, referrer, tabId))
    .toMatchObject({ ...sent, uncertainCount: 1000, deliveryUncertain: true, acceptedBatchItems: links.length });
  expect(sendUrlChunk).toHaveBeenCalledTimes(2);
});

test("a pending link chunk cannot mask unquantified uncertainty from another chunk", async () => {
  const { actions, sendUrlChunk } = setup(remote);
  sendUrlChunk
    .mockResolvedValueOnce({ ...sent, deliveryUncertain: true })
    .mockResolvedValueOnce({ ...sent, pendingCount: 1 });

  expect(await actions.downloadManualUrls(links, referrer, tabId)).toMatchObject({
    deliveryUncertain: true, pendingCount: 1, uncertainCount: 1000, warning: "0 failed, 1000 uncertain, 1 pending",
  });
});

test("cancelling a multi-chunk link selection sends no chunks", async () => {
  const { actions, chooseTarget, sendUrlChunk } = setup(null);

  expect(await actions.downloadManualUrls(links, referrer, tabId)).toEqual({ success: false, cancelled: true });
  expect(chooseTarget).toHaveBeenCalledTimes(1);
  expect(sendUrlChunk).not.toHaveBeenCalled();
});

test("a rejected link chunk stops the batch without choosing another destination or reporting cancellation", async () => {
  const { actions, chooseTarget, sendUrlChunk } = setup(remote);
  sendUrlChunk.mockResolvedValueOnce(rejected);

  const result = await actions.downloadManualUrls(links, referrer, tabId);
  expect(result).toMatchObject({ ...rejected, failedCount: links.length });
  expect(result.warning).toBeUndefined();
  expect(chooseTarget).toHaveBeenCalledTimes(1);
  expect(sendUrlChunk.mock.calls).toEqual([[links.slice(0, 1000), referrer, tabId, remote, 1, 0]]);
});
