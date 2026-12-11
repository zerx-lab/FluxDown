import { expect, test } from "bun:test";
import { CaptureReceipt } from "./capture-receipt";

test("multiple NMH chunks retain successful, failed, and unconfirmed results independently", () => {
  const receipt = new CaptureReceipt();
  receipt.add({ transactionIds: ["review-a"], taskIds: ["local-a"], dispatchedCount: 2, failedCount: 3 });
  receipt.add({ transactionIds: ["review-b"], taskId: "legacy-local-b", failedCount: 1, uncertainCount: 2 });
  receipt.add({ taskIds: ["local-c"], dispatchedCount: 1, uncertainCount: 1 });
  expect(receipt.data()).toEqual({
    transactionIds: ["review-a", "review-b"],
    taskIds: ["local-a", "legacy-local-b", "local-c"],
    dispatchedCount: 3,
    failedCount: 4,
    uncertainCount: 3,
  });
});
