// 外壳通道：带类型的调用与事件。真外壳与测试用假外壳都实现 `HostPort`。
import { restoreError } from "./error";
import type { HostCallName, HostCalls, HostEventMap, HostEventName, LaunchParams } from "./types";

/** 外壳的最小接口。`call` 失败时的错误形状与 NSH 的 `host.call` 相同。 */
export interface HostPort {
  readonly params: LaunchParams;
  /** `timeout` 为毫秒，0 = 不限。 */
  call(name: string, args: unknown, timeout: number): Promise<unknown>;
  on(name: string, listener: (data: unknown) => void): () => void;
}

/** 等待用户操作或长任务的调用不设时限，由外壳或 Rust 决定何时结束。 */
export const NO_TIMEOUT = 0;
export const DEFAULT_TIMEOUT = 30_000;

export async function callHost<K extends HostCallName>(
  port: HostPort,
  name: K,
  args: HostCalls[K]["args"],
  timeout: number = DEFAULT_TIMEOUT,
): Promise<HostCalls[K]["result"]> {
  try {
    return (await port.call(name, args ?? {}, timeout)) as HostCalls[K]["result"];
  } catch (error) {
    throw restoreError(error);
  }
}

export function onHostEvent<K extends HostEventName>(
  port: HostPort,
  name: K,
  listener: (data: HostEventMap[K]) => void,
): () => void {
  return port.on(name, (data) => listener(data as HostEventMap[K]));
}
