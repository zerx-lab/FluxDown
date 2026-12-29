// 一个插件界面的宿主端：调用发往界面所属的主机，换主机或断线后以「离线」失败；组件事件按名字分到
// 与 Web 共用的 `handleCall` / `handlePost`。这里不引用界面与单例，动作由调用方给。
import {
  type BridgeHost,
  callErrorText,
  createPluginAudit,
  handleCall,
  handlePost,
  HOST_POSTS,
  type PluginAudit,
} from "../../../shared/pluginView";
import type { JsonValue } from "../../../shared/protocol";
import type { SessionRpc } from "../../../store/rpc";

/** 界面属于打开时的主机：换过主机或数据不是实时的，就不能再发调用。 */
export const reachable = (
  current: () => { rpc: SessionRpc },
  own: { rpc: SessionRpc; data: { readonly(): boolean } },
): boolean => current().rpc === own.rpc && !own.data.readonly();

const audits = new WeakMap<SessionRpc, PluginAudit>();

/** 审计记在发生动作的那台主机上。 */
export function auditFor(rpc: SessionRpc): PluginAudit {
  let audit = audits.get(rpc);
  if (audit === undefined) {
    audit = createPluginAudit((entries) => rpc.daemon.plugin.auditRecord({ entries }));
    audits.set(rpc, audit);
    rpc.beforeClose.add(audit.flush);
  }
  return audit;
}

export interface SurfaceTarget {
  identity: string;
  privileged: boolean;
  routes: readonly string[];
  rpc: SessionRpc;
  /** 现在不能发调用时返回说明（离线）；可以时为 null。 */
  blocked: () => string | null;
  /** 插件自带界面的特权动作记审计；可移植视图不记。 */
  audit?: PluginAudit;
  portable?: BridgeHost["portable"];
}

export type SurfaceEffects = Pick<BridgeHost, "toast" | "close" | "navigate" | "openUrl" | "copy" | "widen">;

export function surfaceBridge(target: SurfaceTarget, effects: SurfaceEffects): BridgeHost {
  const { identity, rpc, blocked, audit, portable } = target;
  const send = <T>(run: () => Promise<T>): Promise<T> => {
    const reason = blocked();
    return reason === null ? run() : Promise.reject(new Error(reason));
  };
  const check = (): void => {
    const reason = blocked();
    if (reason !== null) throw new Error(reason);
  };
  return {
    ...effects,
    identity,
    privileged: target.privileged,
    routes: target.routes,
    call: (method, params) => send(() => rpc.call(method, params)),
    invoke: (name, args) => send(() => rpc.daemon.plugin.invoke({ identity, name, args: args as JsonValue })),
    audit: audit && ((action, name, outcome) => audit(identity, action, name, outcome)),
    portable: portable && {
      event: (node, event) => {
        check();
        portable.event(node, event);
      },
      image: (id) => send(() => portable.image(id)),
    },
  };
}

export interface ComponentCall {
  id: string;
  name: string;
  data: unknown;
}

export interface ComponentReply {
  id: string;
  value?: unknown;
  error?: string;
}

/** 组件的 `call` 事件：`host.post` 没有应答，被拒时只记日志；`host.call` 一定应答。 */
export function dispatch(host: BridgeHost, { id, name, data }: ComponentCall, reply: (answer: ComponentReply) => void): void {
  if (Object.hasOwn(HOST_POSTS, name)) {
    try {
      handlePost(host, name, data);
    } catch (error) {
      console.warn("plugin view post rejected", error);
    }
    return;
  }
  handleCall(host, name, data).then(
    (value) => reply({ id, value }),
    (error: unknown) => reply({ id, error: callErrorText(error) }),
  );
}
