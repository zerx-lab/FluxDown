// 渲染器用到的宿主通道：即 `nsh` 的 `host`，单独声明是为了让测试替身走同一接口。
import type { HostCalls, HostEvents, HostPosts, PluginParams } from "../protocol";

export interface PortableBridge {
  readonly params: PluginParams;
  on<E extends keyof HostEvents>(name: E, listener: (data: HostEvents[E]) => void): () => void;
  call<M extends keyof HostCalls>(name: M, args: HostCalls[M]["args"]): Promise<HostCalls[M]["result"]>;
  post<P extends keyof HostPosts>(name: P, args: HostPosts[P]): void;
}
