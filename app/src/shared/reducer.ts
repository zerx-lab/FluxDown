// 来源：web/src（快照 / 事件归约、游标判定、规范化、分页载入与 RPC 错误）。只转发具名导出，不写逻辑；app 侧代码不得绕过本目录直接导入 web/src。

export {
  runtimeRetained, WEBHOOK_DELIVERY_LIMIT, mergeWebhookDeliveries, touchedTaskIds, taskById, applyQueueOrder,
  acceptedRuntimeStatus, applyDaemonEvents, applyDaemonEvent, tablesLoading, installTasks, installQueue,
  daemonEventReloadsTables, agentEventReloadsTables, serviceEventReloadsTables, applyAgentEvents,
  applyAgentEvent,
} from "../../../web/src/lib/rpc/apply";

export { judgeFrame } from "../../../web/src/lib/rpc/cursor";
export type { EventCursor, FrameCoverage, CursorVerdict } from "../../../web/src/lib/rpc/cursor";

export {
  TRANSPORT_ERROR_CODE, RpcError, transportError, TransportError, UploadError, errorMessage,
} from "../../../web/src/lib/rpc/error";
export type { RpcErrorInit, UploadErrorKind } from "../../../web/src/lib/rpc/error";

export {
  normalizeTask, normalizeDaemonSnapshot, normalizeAgentSnapshot, normalizeDaemonEvent, normalizeAgentEvent,
  normalizeFrame, normalizeTablePage,
} from "../../../web/src/lib/rpc/normalize";

export { TableSyncError, TableLoad } from "../../../web/src/lib/rpc/tableSync";
export type { TableSyncFailure, LoadedTables } from "../../../web/src/lib/rpc/tableSync";
