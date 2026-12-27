// 已配对且可管理的设备 -> 已保存的主机：取控制凭据，真实连接，成功才入册。
import { signal, untracked } from "nsh";
import { BridgeError } from "../../bridge";
import { RpcError } from "../../shared/reducer";
import { hosts, session } from "../../store";
import { parseEndpoint } from "./endpoint";
import { openLocal } from "./local";
import { dropRecord, type PairingRecord } from "./records";

export interface SaveAttempt {
  busy: boolean;
  /** 这一次用的地址。 */
  endpoint: string;
  /** 上一次没有成功的原因。 */
  error: RpcError | BridgeError | null;
}

export interface SavedResult {
  hostId: string;
  /** 已保存，但协议版本不同，更新其中一端才能连接。 */
  versionDiffers: boolean;
}

const attempts = signal<ReadonlyMap<string, SaveAttempt>>(new Map());
const running = new Map<string, { endpoint: string; result: Promise<SavedResult | null> }>();
/** 指纹 -> 核对后确认不是这台设备的地址。 */
const wrongAddresses = new Map<string, Set<string>>();

export const saveAttempt = (fingerprint: string): SaveAttempt | undefined => attempts().get(fingerprint);

const isWrongDevice = (error: unknown): boolean => error instanceof RpcError && error.reason === "pairingSignatureInvalid";

/** 上一次试的地址上是别的设备：配对仍然有效，要重新找地址。 */
export const saveMisdirected = (fingerprint: string): boolean => isWrongDevice(saveAttempt(fingerprint)?.error);

/** 这个地址核对过，不是这台设备；自动选择时跳过。 */
export function isWrongAddress(fingerprint: string, address: string): boolean {
  const parsed = parseEndpoint(address);
  return parsed !== null && wrongAddresses.get(fingerprint)?.has(parsed.endpoint) === true;
}

/** 对方不认这份凭据，重试没有用，要重新配对。 */
export function saveRefused(fingerprint: string): boolean {
  const error = saveAttempt(fingerprint)?.error;
  if (isWrongDevice(error)) return false;
  return error instanceof RpcError ? error.appCode === "unauthorized" : error?.code === "unauthorized";
}

function note(fingerprint: string, attempt: SaveAttempt | null): void {
  const next = new Map(untracked(attempts));
  if (attempt === null) next.delete(fingerprint);
  else next.set(fingerprint, attempt);
  attempts.set(next);
}

export const savedHost = (fingerprint: string) => hosts.list().find((host) => host.linkFingerprint === fingerprint);

async function store(record: PairingRecord): Promise<SavedResult> {
  const { fingerprint, name, endpoint } = record;
  const local = await openLocal();
  try {
    // 地址来自明文发现，可能是别的设备冒充：核对过身份才拿得到凭据。
    const { token: accessKey } = await local.link.controlCredential({ fingerprint, address: endpoint });
    const known = untracked(() => savedHost(fingerprint));
    // 重新配对后旧密钥已经失效：主机此刻连不上也要先换掉。
    if (known !== undefined) {
      const { id } = await hosts.update({ id: known.id, endpoint, accessKey });
      return { hostId: id, versionDiffers: false };
    }
    const host = { name, endpoint, accessKey, linkFingerprint: fingerprint };
    try {
      return { hostId: (await hosts.add(host)).id, versionDiffers: false };
    } catch (error) {
      if (!(error instanceof BridgeError) || error.code !== "protocolIncompatible") throw error;
    }
    // 再试多少次都连不上：先存下来，才能从这里更新主机。
    const { id } = await hosts.add({ ...host, verify: false });
    // 试连一次，`hostUpdate` 由此判断该更新哪一端。
    await session.probe(id);
    return { hostId: id, versionDiffers: true };
  } finally {
    local.close();
  }
}

/** 没有成功时为 null，原因见 {@link saveAttempt}，记录留着以便重试。同一台设备同时只跑一次。 */
export function saveHost(record: PairingRecord): Promise<SavedResult | null> {
  const { fingerprint, endpoint } = record;
  const current = running.get(fingerprint);
  if (current?.endpoint === endpoint) return current.result;
  if (current !== undefined) return current.result.then((saved) => saved ?? saveHost(record));
  note(fingerprint, { busy: true, endpoint, error: null });
  const result = store(record)
    .then((saved) => {
      note(fingerprint, null);
      wrongAddresses.delete(fingerprint);
      dropRecord(fingerprint);
      return saved;
    })
    .catch((error: RpcError | BridgeError) => {
      // 对方已经解除配对，再试也不会成功。
      if (error instanceof RpcError && error.reason === "peerNotPaired") dropRecord(fingerprint);
      if (isWrongDevice(error)) wrongAddresses.set(fingerprint, new Set(wrongAddresses.get(fingerprint)).add(endpoint));
      note(fingerprint, { busy: false, endpoint, error });
      return null;
    })
    .finally(() => running.delete(fingerprint));
  running.set(fingerprint, { endpoint, result });
  return result;
}
