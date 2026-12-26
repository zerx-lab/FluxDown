// 来源：web/src（类型化 RPC 方法工厂；传入宿主的 call 即可）。只转发具名导出，不写逻辑；app 侧代码不得绕过本目录直接导入 web/src。

export type { CallOptions, RpcCall } from "../../../web/src/lib/rpc/call";

export { createAgentMethods } from "../../../web/src/lib/rpc/methods/agent";

export { createDaemonMethods } from "../../../web/src/lib/rpc/methods/daemon";

export { createSystemMethods } from "../../../web/src/lib/rpc/methods/system";
