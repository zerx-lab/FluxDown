// RPC 调用函数的契约：方法工厂（`methods/*`）只依赖它，具体传输由宿主注入
// （Web = client.ts 的 WebSocket 连接，NSH = 原生外壳）。

export interface CallOptions {
  /** 请求超时（ms），默认 30s。0 = 等待写操作回执或断线，不由客户端定时判失败。 */
  timeoutMs?: number
}

/** 发出一次请求并返回 wire 结果；失败以 `RpcError` 拒绝。 */
export type RpcCall = <R = unknown>(method: string, params?: object, options?: CallOptions) => Promise<R>
