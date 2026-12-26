// 外壳桥接的入口：`native.<域>.<动作>`、`onHost(事件)`、`launch` 启动参数。
import { host, platform } from "nsh";
import type { HostPort } from "./call";
import { onHostEvent } from "./call";
import { createFakeHost } from "./fake/host";
import type { Native } from "./native";
import { createNative } from "./native";
import type { HostEventMap, HostEventName, LaunchParams } from "./types";

export { BridgeError, isCancelled } from "./error";
export type { HostPort } from "./call";
export type { CoreRequest, Native } from "./native";
export { createFakeHost, SAMPLE_HOSTS, sampleCapture } from "./fake/host";
export type { FakeCallRecord, FakeHost, FakeHostOverrides } from "./fake/host";
export type { FakeMismatch } from "./fake/hostUpdate";
export * from "./types";

/** 一个外壳的全部能力。界面用下面的单例；测试用 `createBridge(fake.port)` 另建。 */
export interface Bridge {
  readonly launch: LaunchParams;
  readonly native: Native;
  /** 监听外壳事件，返回停止函数；在组件里注册的随组件停止。 */
  on<K extends HostEventName>(name: K, listener: (data: HostEventMap[K]) => void): () => void;
}

export function createBridge(port: HostPort): Bridge {
  return {
    launch: port.params,
    native: createNative(port),
    on: (name, listener) => onHostEvent(port, name, listener),
  };
}

function systemPort(): HostPort {
  // `nsh run` 装的是 NSH 自己的开发宿主，里面没有外壳和下载核心，只能用内存里的演示数据看界面；发布构建里这一段被移除。
  if (process.env.NODE_ENV !== "production" && !host.available()) {
    console.warn("没有原生外壳，界面显示的是演示数据。运行真实应用：task app:ios 或 task app:android");
    const params = platform.os === "ios" ? ({ platform: "ios", osVersion: platform.version } as const) : undefined;
    return createFakeHost({ autoplay: true, params }).port;
  }
  return {
    params: host.params as unknown as LaunchParams,
    call: (name, args, timeout) => host.call<unknown>(name, args, { timeout }),
    on: (name, listener) => host.on<unknown>(name, listener),
  };
}

export const bridge: Bridge = createBridge(systemPort());
export const native: Native = bridge.native;
export const launch: LaunchParams = bridge.launch;
export const onHost: Bridge["on"] = bridge.on;
