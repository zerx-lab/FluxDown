// 主机的 API 服务：开关、端口与访问密钥。改了端口或密钥，这台手机保存的连接信息要一起换，否则下次连不上。
import { signal, untracked } from "nsh";
import { Haptics } from "nsh/mobile";
import { BridgeError, LOCAL_HOST_ID, native } from "../../../bridge";
import { t } from "../../../i18n";
import { RpcError } from "../../../shared/reducer";
import { randomAccessKey } from "../../../shared/settings";
import { hostErrorText, type PageHost, reasonOf, toast } from "../../../shell";
import { hosts, session, type TargetSession } from "../../../store";
import { parseEndpoint } from "../../pairing/endpoint";

const CAPABILITY = "agent.gateway";

/** 不能用的原因；还没连上时不下结论。 */
export function gatewayUnavailable(): string | null {
  if (session.hostId() === LOCAL_HOST_ID) return t("appApiLocalOnly");
  const hello = session.hello();
  return hello === null || hello.capabilities.includes(CAPABILITY) ? null : t("appApiHostUnsupported");
}

/** 在这部手机上找 API 的人，多半是想把浏览器的下载交给 FluxDown。别的主机更新后就有，不指到别处。 */
export const gatewayInstead = () =>
  session.hostId() === LOCAL_HOST_ID ? { page: "browser", hint: (page: string) => t("appApiInstead", { page }) } : null;

/** 主机的网页地址，不带末尾斜杠；地址写法不对时为空串。 */
export const baseUrl = (hostId: string): string => parseEndpoint(hosts.get(hostId)?.endpoint ?? "")?.endpoint ?? "";

export async function copySecret(text: string): Promise<void> {
  try {
    await native.clipboard.write({ text, sensitive: true });
    toast.show({ text: t("apiServiceCopied") });
  } catch (error) {
    toast.show({ tone: "error", text: reasonOf(error) });
  }
}

export async function copyPlain(text: string): Promise<void> {
  try {
    await native.clipboard.write({ text });
    toast.show({ text: t("apiServiceCopied") });
  } catch (error) {
    toast.show({ tone: "error", text: reasonOf(error) });
  }
}

/** 请求可能已经生效、只是没收到答复。 */
const uncertain = (error: unknown): boolean =>
  (error instanceof RpcError && (error.appCode === "timeout" || error.appCode === "unavailable") && error.data?.dispatchNotDelivered !== true) ||
  (error instanceof BridgeError && (error.code === "timeout" || error.code === "unavailable"));

const refused = (error: unknown): boolean => error instanceof BridgeError && error.code === "unauthorized";

export type ChangeResult =
  | { kind: "changed" }
  /** 主机没有改，原来的继续有效。 */
  | { kind: "kept"; reason: string }
  /** 主机没有改，但它也不认这台手机保存的密钥。 */
  | { kind: "refused"; reason: string }
  /** 主机已经改了，这台手机没能存下新的。 */
  | { kind: "unsaved"; reason: string }
  /** 没收到答复，也没能确认是哪一种。 */
  | { kind: "unknown"; reason: string };

/** 配对的主机用配对凭据连接，换访问密钥不影响它。 */
const usesKey = (hostId: string): boolean => hosts.get(hostId)?.linkFingerprint == null;

/** 只换这台手机保存的；主机已换、手机没存下时用它重试。 */
export async function saveKeyHere(hostId: string, accessKey: string): Promise<ChangeResult> {
  if (!usesKey(hostId)) return { kind: "changed" };
  try {
    await hosts.update({ id: hostId, accessKey });
    return { kind: "changed" };
  } catch (error) {
    return { kind: "unsaved", reason: reasonOf(error, hosts.name(hostId)) };
  }
}

/** 没收到答复时用新密钥真实连接一次，由主机的回答判断换没换。 */
async function settleKey(hostId: string, accessKey: string, reason: string): Promise<ChangeResult> {
  if (!usesKey(hostId)) return { kind: "unknown", reason };
  try {
    await hosts.update({ id: hostId, accessKey, verify: true });
    return { kind: "changed" };
  } catch (error) {
    return refused(error) ? { kind: "kept", reason } : { kind: "unknown", reason };
  }
}

const openFailure = (hostId: string, error: unknown): string =>
  error instanceof BridgeError ? hostErrorText(hostId, error) : reasonOf(error, hosts.name(hostId));

/**
 * 先换主机上的，再换这台手机保存的。新密钥由手机生成，中途断线也知道它是什么。
 * 用自己的会话发送：期间换到别的主机，请求也不会中断或发错。
 * `doubtful` 表示这个密钥上次发出后没收到答复，主机可能已经只认它。
 */
export async function changeKey(hostId: string, accessKey: string, doubtful = false): Promise<ChangeResult> {
  const name = hosts.name(hostId);
  let target: TargetSession;
  try {
    target = await session.openTarget(hostId, { own: true });
  } catch (error) {
    const reason = openFailure(hostId, error);
    const oldRefused = refused(error) && usesKey(hostId);
    if (!doubtful && !oldRefused) return { kind: "kept", reason };
    const settled = await settleKey(hostId, accessKey, reason);
    return settled.kind === "kept" && oldRefused ? { kind: "refused", reason } : settled;
  }
  try {
    await target.rpc.agent.gateway.patch({ userToken: accessKey });
  } catch (error) {
    const reason = reasonOf(error, name);
    return uncertain(error) ? settleKey(hostId, accessKey, reason) : { kind: "kept", reason };
  } finally {
    void target.close();
  }
  return saveKeyHere(hostId, accessKey);
}

/** 直接连这个端口的主机，地址跟着换；经反向代理访问的不变。 */
function movedEndpoint(hostId: string, from: number, to: number): string | null {
  const endpoint = parseEndpoint(hosts.get(hostId)?.endpoint ?? "")?.endpoint;
  const match = endpoint?.match(/^(https?:\/\/(?:\[[^\]]*\]|[^:/]+)):(\d+)(.*)$/);
  return match && Number(match[2]) === from ? `${match[1]}:${to}${match[3]}` : null;
}

/** 同样用自己的会话：离开页面或换主机时提交的端口也能发到。 */
export async function changePort(host: PageHost, from: number, port: number): Promise<ChangeResult> {
  const { hostId } = host;
  const endpoint = untracked(() => movedEndpoint(hostId, from, port));
  let target: TargetSession;
  try {
    target = await session.openTarget(hostId, { own: true });
  } catch (error) {
    return { kind: "kept", reason: openFailure(hostId, error) };
  }
  try {
    await target.rpc.agent.gateway.patch({ port });
  } catch (error) {
    const reason = reasonOf(error, host.name());
    if (!uncertain(error)) return { kind: "kept", reason };
    if (endpoint === null) return { kind: "unknown", reason };
    try {
      await hosts.update({ id: hostId, endpoint, verify: true });
      return { kind: "changed" };
    } catch {
      return { kind: "unknown", reason };
    }
  } finally {
    void target.close();
  }
  if (endpoint === null) return { kind: "changed" };
  try {
    await hosts.update({ id: hostId, endpoint });
    return { kind: "changed" };
  } catch (error) {
    return { kind: "unsaved", reason: reasonOf(error, host.name()) };
  }
}

export interface KeyReader {
  /** 已显示的明文；遮住时为 null。 */
  shown: () => string | null;
  busy: () => boolean;
  /** 验证身份后读取；取消或失败时为 null，失败已提示。 */
  read: () => Promise<string | null>;
  reveal: () => Promise<void>;
  hide: () => void;
}

export function createKeyReader(host: PageHost): KeyReader {
  const shown = signal<string | null>(null);
  const busy = signal(false);
  const read = async (): Promise<string | null> => {
    const known = untracked(shown);
    if (known !== null) return known;
    if (untracked(busy)) return null;
    busy.set(true);
    try {
      const { ok } = await native.secure.authenticate({ reason: t("appApiKeyAuth") });
      return ok ? (await host.rpc.agent.gateway.revealToken()).userToken : null;
    } catch (error) {
      if (!(error instanceof BridgeError && error.code === "cancelled")) {
        Haptics.notification("error");
        toast.show({ tone: "error", text: reasonOf(error, host.name()) });
      }
      return null;
    } finally {
      busy.set(false);
    }
  };
  return {
    shown,
    busy,
    read,
    async reveal() {
      const key = await read();
      if (key !== null) shown.set(key);
    },
    hide: () => shown.set(null),
  };
}

export const newKey = (): string => randomAccessKey();
