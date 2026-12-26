// 在别的主机的配对名册里认出这部手机。协议不直接给出手机自己的指纹，但手机签发的控制凭据写着它：
// `fdl1.<签发方指纹>.<校验>`。签发只在手机上进行，不联网。
import { computed, effect, signal, untracked } from "nsh";
import { bridge } from "../../bridge";
import { currentDeviceId } from "../../shared/downloads";
import type { LinkDeviceInfo } from "../../shared/protocol";
import { logFailure } from "../../store/log";
import type { Phone } from "./phone";

/** 安装后不再变化，取到一次就一直可用。 */
const fingerprint = signal<string | null>(null);

/**
 * 组件体内调用，返回的判断是响应式的。先认指纹，再认账号里的设备 id；手机没有可控制的配对、
 * 也没有登录时认不出来，一律为 false。
 */
export function useThisPhone(phone: Phone): (device: Pick<LinkDeviceInfo, "fingerprint" | "cloudDeviceId">) => boolean {
  /** 哪台主机都行，凭据里写的都是这部手机。 */
  const issuer = computed(() => {
    const links = phone.data()?.agentField("linkedDevices") ?? [];
    return links.find((link) => link.controllable === true && !link.revoked)?.fingerprint;
  });
  effect(() => {
    const target = issuer();
    const rpc = phone.rpc();
    if (target === undefined || rpc === null || untracked(fingerprint) !== null) return;
    rpc.agent.link.controlCredential({ fingerprint: target }).then(
      ({ token }) => fingerprint.set(token.split(".")[1] ?? null),
      (error: unknown) => logFailure(bridge, "agent.link.controlCredential", error),
    );
  });
  const cloudId = () => {
    const data = phone.data();
    return data === null ? null : currentDeviceId(data.agentField("session") ?? null, data.agentField("cloudDevices") ?? []);
  };
  return (device) => device.fingerprint === fingerprint() || (device.cloudDeviceId !== undefined && device.cloudDeviceId === cloudId());
}
