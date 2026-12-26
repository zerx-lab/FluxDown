// 与这台手机上的引擎之间专用的一条会话。配对与发起凭据都在本机，与当前选中的主机无关；
// 单独开一条，配对途中切换主机才不会把它一起关掉。
import { signal, untracked } from "nsh";
import { LOCAL_HOST_ID } from "../../bridge";
import type { LinkDeviceInfo } from "../../shared/protocol";
import { session, type TargetSession } from "../../store";

const NONE: readonly LinkDeviceInfo[] = [];
const active = signal<TargetSession | null>(null);
let opening: Promise<TargetSession> | null = null;
let users = 0;

export interface LocalLink {
  readonly link: TargetSession["rpc"]["agent"]["link"];
  /** 用完调用一次；最后一个使用者离开时关闭会话。 */
  close(): void;
}

function release(): void {
  users -= 1;
  if (users > 0) return;
  const target = untracked(active);
  active.set(null);
  void target?.close();
}

/** 还没有打开或已经结束时另开一条；同时来的共用一次打开。 */
function acquire(): Promise<TargetSession> {
  const held = untracked(active);
  if (held !== null && untracked(() => held.data.phase()) !== "failed") return Promise.resolve(held);
  opening ??= session
    .openTarget(LOCAL_HOST_ID, { own: true })
    .then((target) => {
      void held?.close();
      active.set(target);
      return target;
    })
    .finally(() => {
      opening = null;
    });
  return opening;
}

/** 引擎没有启动时以 `BridgeError` 拒绝。 */
export async function openLocal(): Promise<LocalLink> {
  users += 1;
  try {
    const { rpc } = await acquire();
    return { link: rpc.agent.link, close: release };
  } catch (error) {
    release();
    throw error;
  }
}

/** 这台手机上的配对名册；只在有人持有 {@link openLocal} 时有内容。 */
export const localDevices = (): readonly LinkDeviceInfo[] => active()?.data.agentField("linkedDevices") ?? NONE;

/** 仍然有效的那一条；对方已解除的不算。 */
export const localDevice = (fingerprint: string): LinkDeviceInfo | undefined =>
  localDevices().find((device) => device.fingerprint === fingerprint && !device.revoked);
