import { expect, test } from "bun:test";
import { captureReceiptsOf } from "./capture-receipts";
import { sendNmhBatch } from "./nmh-download-batch";

const unexpectedLegacy = () => {
  throw new Error("batch must not be replayed through legacy delivery");
};

test("a lost later NMH reply retains earlier receipts and their original URL positions", async () => {
  const sent: string[] = [];
  const items = ["direct.zip", "first.zip", "third.zip", "unconfirmed.zip", "unsent.zip"];
  const response = await sendNmhBatch(
    [[items[0]], items.slice(1, 3), [items[3]], [items[4]]],
    async (chunk) => {
      sent.push(...chunk);
      if (chunk[0] === items[0]) return { success: true, data: { taskIds: ["direct"], dispatchedCount: 1 } };
      if (chunk[0] === items[1]) return { success: true, data: { transactionIds: ["a", "b"], pendingCount: 2 } };
      return { success: false, message: "timeout", deliveryUncertain: true };
    },
    unexpectedLegacy,
  );
  expect(sent).toEqual(items.slice(0, 4));
  expect(response.success).toBe(false);
  expect(response.deliveryUncertain).toBe(true);
  expect(response.data).toMatchObject({
    transactionIds: [null, "a", "b", null, null],
    taskIds: ["direct", null, null, null, null],
    dispatchedCount: 1, pendingCount: 2, uncertainCount: 1, failedCount: 1,
  });
  expect(captureReceiptsOf(response.data).map(({ id, itemIndex }) => [id, items[itemIndex]])).toEqual([
    ["a", "first.zip"], ["b", "third.zip"],
  ]);
});

test("settled modern receipts remain pollable without inflating the pending count of legacy chunks", async () => {
  const response = await sendNmhBatch(
    [["modern"], ["legacy", "rejected"]],
    async ([item]) => item === "modern"
      ? { success: true, data: { transactionIds: ["settled"], pendingCount: 0 } }
      : { success: true, data: { transactionIds: ["waiting", null] } },
    unexpectedLegacy,
  );
  expect(response.data).toMatchObject({ pendingCount: 1 });
  expect(captureReceiptsOf(response.data)).toEqual([
    { id: "settled", itemIndex: 0 }, { id: "waiting", itemIndex: 1 },
  ]);
});

test("an action rejection after admission does not replay the prefix through legacy delivery", async () => {
  const response = await sendNmhBatch(
    [["first"], ["second"]],
    async ([item]) => item === "first"
      ? { success: true, data: { transactionIds: ["admitted"] } }
      : { success: false, message: "unknown action: batch_download" },
    unexpectedLegacy,
  );
  expect(response.message).toMatch(/^partial batch:/);
  expect(captureReceiptsOf(response.data)).toEqual([{ id: "admitted", itemIndex: 0 }]);
});

test("a pre-send refusal after one batch chunk was admitted cannot trigger whole-batch fallback", async () => {
  const response = await sendNmhBatch(
    [["first"], ["second"]],
    async ([item]) => item === "first"
      ? { success: true, data: { transactionIds: ["admitted"] } }
      : { success: false, message: "capture unavailable", deliveryNotSent: true },
    unexpectedLegacy,
  );
  expect(response.deliveryNotSent).toBeUndefined();
  expect(captureReceiptsOf(response.data)).toEqual([{ id: "admitted", itemIndex: 0 }]);
});

test("an uncertain admission is not lost when the next chunk succeeds", async () => {
  const response = await sendNmhBatch(
    [["first"], ["second"]],
    async ([item]) => item === "first"
      ? { success: true, deliveryUncertain: true }
      : { success: true, data: { transactionIds: ["second-tx"] } },
    unexpectedLegacy,
  );
  expect(response).toMatchObject({ success: true, deliveryUncertain: true });
  expect(captureReceiptsOf(response.data)).toEqual([{ id: "second-tx", itemIndex: 1 }]);
});
