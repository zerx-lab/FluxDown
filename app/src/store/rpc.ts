// 一条会话的协议方法，类型与参数同 Web。
import type { RpcCall } from "../shared/methods";
import { createAgentMethods, createDaemonMethods, createSystemMethods } from "../shared/methods";

export class SessionRpc {
  /** 工厂没有覆盖的方法（`session.*`）用它；失败以 `RpcError` 拒绝。 */
  readonly call: RpcCall;
  readonly agent;
  readonly daemon;
  readonly system;

  constructor(call: RpcCall) {
    this.call = call;
    this.agent = createAgentMethods(call);
    this.daemon = createDaemonMethods(call);
    this.system = createSystemMethods(call);
  }
}
