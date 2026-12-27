// 多个链接的提交：投到一台主机，或下发给几台设备。
export { BatchNotice } from "./BatchNotice";
export { BatchStatus, type BatchStatusProps } from "./BatchStatus";
export { type Dispatched, dispatchToDevices, type DispatchJob, type DispatchOptions, type DispatchResult } from "./dispatch";
export {
  acceptBatch,
  batchHoldsPanel,
  batchProgress,
  batchShown,
  batchWith,
  closeBatch,
  dropAdded,
  hideBatch,
  leaveBatch,
  narrowBatch,
  registerBatch,
  resumeBatch,
  type Run,
  shownRun,
  startImport,
  trackBatch,
} from "./runs";
export type { BatchItem, BatchLink, BatchOrigin } from "./types";
