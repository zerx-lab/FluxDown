// 与一台主机的连接：它就是当前主机时共用会话，否则界面可见期间另开一条，离开即关闭，静置时不耗电。
import { computed, effect, signal, untracked } from "nsh";
import type { BridgeError } from "../../bridge";
import { RpcError } from "../../shared/reducer";
import { hosts, session, type SessionRpc, type TargetSession } from "../../store";

export interface HostLink {
  /** 整条会话；还没连上时为 `null`。由本钩子关闭。 */
  session(): Omit<TargetSession, "close"> | null;
  /** 还没连上时为 `null`；断线后仍是最后一份数据。 */
  data(): TargetSession["data"] | null;
  rpc(): SessionRpc | null;
  /** 打不开或已经结束的原因。 */
  error(): BridgeError | null;
  retry(): void;
}

/** 请求可能已经送到主机，只是没有收到答复。 */
export const answerLost = (error: unknown): boolean =>
  error instanceof RpcError &&
  (error.appCode === "unavailable" || error.appCode === "timeout") &&
  error.requestDelivery !== "notSent" &&
  error.data?.dispatchNotDelivered !== true;

/** 组件体内调用。 */
export function useHostLink(hostId: () => string, active: () => boolean): HostLink {
  const own = signal<TargetSession | null>(null);
  const failure = signal<BridgeError | null>(null);
  const attempt = signal(0);
  const endpoint = computed(() => hosts.get(hostId())?.endpoint);
  const refused = computed(() => hosts.failure(hostId()) !== null);
  const shared = () => (session.hostId() === hostId() ? session.current() : null);
  const link = () => shared() ?? own();

  effect(() => {
    attempt();
    const target = hostId();
    // 没有地址：主机已经移除。
    if (!active() || shared() !== null || endpoint() === undefined) return;
    let left = false;
    let opened: TargetSession | null = null;
    untracked(() => {
      failure.set(null);
      session.openTarget(target).then(
        (connection) => {
          if (left) {
            void connection.close();
            return;
          }
          opened = connection;
          own.set(connection);
        },
        (error: BridgeError) => {
          if (!left) failure.set(error);
        },
      );
    });
    return () => {
      left = true;
      own.set(null);
      void opened?.close();
    };
  });
  // 别处连上了这台主机，或刚换过密钥：这里还停在失败时的样子，再试一次。
  effect(() => {
    if (refused()) return;
    const ended = untracked(() => failure() !== null || own()?.data.phase() === "failed");
    if (ended) attempt.update((count) => count + 1);
  });

  return {
    session: link,
    data: () => link()?.data ?? null,
    rpc: () => link()?.rpc ?? null,
    error: () => (link() === null ? failure() : (link()?.data.error() ?? null)),
    retry: () => {
      if (untracked(shared) !== null) void session.retry();
      else attempt.update((count) => count + 1);
    },
  };
}
