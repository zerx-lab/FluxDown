// 应用级的配对状态：同时只有一次配对，不随面板关闭而中断。
import { signal, untracked } from "nsh";
import { Haptics } from "nsh/mobile";
import { bridge, BridgeError } from "../../bridge";
import { t } from "../../i18n";
import type { LinkDeviceInfo } from "../../shared/protocol";
import { RpcError } from "../../shared/reducer";
import { hosts } from "../../store";
import { logFailure } from "../../store/log";
import { router, switchHost, toast } from "../../shell";
import { type Answer, askPeer, endWait, finishPairing, panelOpen, RESULT_MS, resultFromRoster } from "./answer";
import { parseEndpoint } from "./endpoint";
import { localDevice, type LocalLink, openLocal } from "./local";
import { dropRecord, ownsRecord, type PairingRecord, putRecord, records } from "./records";
import { isWrongAddress, saveAttempt, saveHost, saveMisdirected, saveRefused } from "./save";
import { pairingErrorText, saveErrorText } from "./text";

/** 对方从看到短码起有 60 秒决定。 */
const DECISION_MS = 60_000;

export interface PairingTarget {
  name: string;
  address: string;
}

export type PairingState =
  | { step: "idle" }
  | { step: "connecting"; name: string }
  | { step: "compare"; name: string; fingerprint: string; sas: string; deadline: number }
  /** `sas` 为 null：应用重启后接着等，短码已不在手上。 */
  | { step: "waiting"; name: string; fingerprint: string; sas: string | null; deadline: number }
  /** 没有收到对方的答复，还会再问。 */
  | { step: "unanswered"; name: string; fingerprint: string }
  /** 问不到结论了：对方可能已显示配对成功。 */
  | { step: "unknown"; name: string; fingerprint: string }
  | { step: "saving"; name: string; fingerprint: string }
  /** `hostId` 为 null：对方不接受管理，只能向它发送下载。 */
  | { step: "done"; name: string; hostId: string | null }
  /** 已保存为主机，但版本不同，要先更新其中一端。 */
  | { step: "outdated"; name: string; hostId: string }
  /** 已配对，暂时连不上；`wrongDevice`：那个地址上是别的设备。 */
  | { step: "later"; name: string; fingerprint: string; reason: string; wrongDevice: boolean }
  | { step: "mismatch"; name: string }
  | { step: "failed"; name: string; reason: string; controlUnsupported: boolean };

export const pairing = signal<PairingState>({ step: "idle" });

/** 还可以取消：双方尚未配对成立。 */
export const pairingOpen = (): boolean => {
  const { step } = pairing();
  return step === "connecting" || step === "compare" || step === "waiting" || step === "unanswered";
};
export const pairingRunning = (): boolean => pairingOpen() || pairing().step === "saving";

interface Run {
  cancelled: boolean;
  decide?: (accept: boolean) => void;
  /** 对方表态之前撤回。 */
  abort?: () => void;
}

let current: Run | null = null;

const showPanel = () => router.present({ name: "pairing" });

/** 主机页有更新区，写明该更新哪一端与进展。 */
export const openHost = (hostId: string): void => router.open({ name: "host", hostId }, "devices");

/** 被取消或取代的那一次不再改界面。 */
function show(run: Run, state: PairingState): void {
  if (run.cancelled || current !== run) return;
  pairing.set(state);
  if (state.step === "failed") Haptics.notification("error");
  const warns = state.step === "outdated" || state.step === "unknown" || (state.step === "later" && state.wrongDevice);
  if (warns) Haptics.notification("warning");
  else if (state.step === "done" || state.step === "later") Haptics.notification("success");
  if (untracked(panelOpen)) return;
  if (state.step === "failed") {
    toast.show({ tone: "error", text: t("appPairFailedWith", { device: state.name }), action: { label: t("appView"), onPress: showPanel } });
  } else if (state.step === "unanswered") {
    toast.show({ text: t("appPairUnanswered", { device: state.name }), action: { label: t("appView"), onPress: showPanel } });
  } else if (state.step === "unknown") {
    toast.show({ tone: "error", text: t("appPairUnknown", { device: state.name }), action: { label: t("appView"), onPress: showPanel } });
  } else if (state.step === "later") {
    toast.show({ text: t("appPairLater", { device: state.name }) });
  } else if (state.step === "outdated") {
    const { name, hostId } = state;
    toast.show({ text: t("appPairOutdated", { device: name }), action: { label: t("appView"), onPress: () => openHost(hostId) } });
  } else if (state.step === "done") {
    const { hostId } = state;
    toast.show({
      text: t("localPairingPaired", { device: state.name }),
      action: hostId === null ? undefined : { label: t("densityHintSwitchAction"), onPress: () => void switchHost(hostId) },
    });
  }
}

function fail(run: Run, name: string, error: unknown): void {
  const controlUnsupported =
    error instanceof RpcError && (error.reason === "pairingVersionMismatch" || error.reason === "peerOutdated");
  show(run, { step: "failed", name, reason: pairingErrorText(error), controlUnsupported });
}

/** 这一次没有配成：清掉它的记录，不碰后一次的。 */
function dropOwn(record: PairingRecord): void {
  if (ownsRecord(record)) dropRecord(record.fingerprint);
}

/** 取消之后才到的成功：本来没有配对过的，撤销这次配对；配对过的，换上新的凭据，不打扰用户。 */
async function undo(record: PairingRecord): Promise<void> {
  if (!ownsRecord(record)) return;
  if (record.known) {
    if (untracked(() => hosts.list()).some((host) => host.linkFingerprint === record.fingerprint)) await saveHost(record);
    dropRecord(record.fingerprint);
    return;
  }
  try {
    const local = await openLocal();
    try {
      if (!ownsRecord(record)) return;
      await local.link.remove({ fingerprint: record.fingerprint });
    } finally {
      local.close();
    }
    dropOwn(record);
  } catch (error) {
    // 记录还在，下次启动再撤销。
    logFailure(bridge, "pairing.undo", error);
  }
}

/** 配对已成立：能管理的保存为主机，不能管理的到此为止。 */
async function settle(run: Run, record: PairingRecord, device: LinkDeviceInfo | undefined): Promise<void> {
  if (run.cancelled) return undo(record);
  const { fingerprint } = record;
  const name = device?.name || record.name;
  if (device !== undefined && device.controllable !== true) {
    dropRecord(fingerprint);
    show(run, { step: "done", name, hostId: null });
    return;
  }
  await store(run, { ...record, name, state: "paired" });
}

/** 同一台设备可能有几个地址，其中也可能有冒充的：逐个核对，用第一个通过的。 */
async function store(run: Run, record: PairingRecord, endpoints: readonly string[] = [record.endpoint]): Promise<void> {
  const { fingerprint, name } = record;
  const recorded = () => untracked(records).find((item) => item.fingerprint === fingerprint);
  const previous = recorded()?.endpoint;
  show(run, { step: "saving", name, fingerprint });
  for (const endpoint of endpoints) {
    putRecord({ ...record, endpoint });
    const saved = await saveHost({ ...record, endpoint });
    if (saved !== null) {
      const { hostId, versionDiffers } = saved;
      show(run, { step: versionDiffers ? "outdated" : "done", name, hostId });
      return;
    }
    // 身份已经核对过，只是没有连上：不用再试别的地址。
    if (untracked(() => saveAttempt(fingerprint))?.error instanceof BridgeError) break;
  }
  const error = untracked(() => saveAttempt(fingerprint))?.error;
  const left = recorded();
  // 对方已经解除配对时记录不再保留，没有可重试的。
  if (left === undefined) {
    fail(run, name, error);
    return;
  }
  const endpoint = endpoints.find((item) => !isWrongAddress(fingerprint, item)) ?? previous ?? left.endpoint;
  if (endpoint !== left.endpoint) putRecord({ ...left, endpoint });
  const wrongDevice = untracked(() => saveMisdirected(fingerprint));
  show(run, { step: "later", name, fingerprint, reason: saveErrorText(error, name), wrongDevice });
}

async function pair(run: Run, target: PairingTarget, endpoint: string, code: string, requestControl: boolean): Promise<void> {
  let local: LocalLink | null = null;
  let name = target.name;
  try {
    local = await openLocal();
    const { link } = local;
    const started = await link.pairBegin({ address: target.address.trim(), code, requestControl });
    const { token, peerFingerprint: fingerprint, sas } = started;
    name = started.peerName || name;
    const deadline = Date.now() + DECISION_MS;

    const accepted = !run.cancelled && (await compare(run, { step: "compare", name, fingerprint, sas, deadline }));
    if (!accepted) {
      await link.pairFinish({ token, accept: false }).catch((error: unknown) => logFailure(bridge, "pairing.reject", error));
      return;
    }

    const known = untracked(() => localDevice(fingerprint)) !== undefined;
    const record: PairingRecord = { fingerprint, name, endpoint, startedAt: Date.now(), known, state: "confirming" };
    putRecord(record);
    run.abort = () => {
      putRecord({ ...record, state: "cancelled" });
      finishPairing(token, false).catch((error: unknown) => logFailure(bridge, "pairing.abort", error));
      endWait();
    };
    show(run, { step: "waiting", name, fingerprint, sas, deadline });

    let answer: Answer;
    try {
      answer = await askPeer(run, record, token, () => show(run, { step: "unanswered", name, fingerprint }));
    } catch (error) {
      dropOwn(record);
      throw error;
    }
    if (typeof answer === "object") {
      await settle(run, record, answer.device);
      return;
    }
    dropOwn(record);
    if (answer === "unknown") show(run, { step: "unknown", name, fingerprint });
    else show(run, { step: "failed", name, reason: t("errReasonPairingRejected"), controlUnsupported: false });
  } catch (error) {
    fail(run, name, error);
  } finally {
    local?.close();
  }
}

/** 等用户核对；对方的决定时限一过就作废。 */
function compare(run: Run, state: PairingState & { step: "compare" }): Promise<boolean> {
  return new Promise((resolve) => {
    const timer = setTimeout(() => {
      show(run, { step: "failed", name: state.name, reason: t("errReasonPairingSessionExpired"), controlUnsupported: false });
      resolve(false);
    }, state.deadline - Date.now());
    run.decide = (accept) => {
      clearTimeout(timer);
      resolve(accept);
    };
    show(run, state);
  });
}

function start(): Run {
  const run: Run = { cancelled: false };
  current = run;
  return run;
}

/** 地址写法不对时返回 false，什么都没有开始。 */
export function beginPairing(target: PairingTarget, code: string, requestControl = true): boolean {
  const parsed = parseEndpoint(target.address);
  if (parsed === null || untracked(pairingRunning)) return false;
  const run = start();
  show(run, { step: "connecting", name: target.name });
  void pair(run, target, parsed.endpoint, code, requestControl);
  return true;
}

/** 早已配对、可以管理，只是没有保存为主机：不用再输配对码。`addresses` 按先后逐个核对。 */
export function connectPaired(device: LinkDeviceInfo, addresses: readonly string[]): boolean {
  const endpoints = addresses.flatMap((address) => parseEndpoint(address)?.endpoint ?? []);
  const [endpoint] = endpoints;
  if (endpoint === undefined || untracked(pairingRunning)) return false;
  const { fingerprint, name } = device;
  void store(start(), { fingerprint, name, endpoint, startedAt: Date.now(), known: true, state: "paired" }, endpoints);
  return true;
}

/** 「已配对，待连接」的再试一次，结果显示在面板里。 */
export function retryPaired(fingerprint: string): void {
  const record = untracked(records).find((item) => item.fingerprint === fingerprint);
  if (record !== undefined && !untracked(pairingRunning)) void store(start(), record);
}

/** 两边数字一致。 */
export function confirmDigits(): void {
  Haptics.impact("light");
  current?.decide?.(true);
}

/** 取消正在进行的配对。`mismatch`：数字不一致，接着要求对方也取消。 */
export function cancelPairing(reason?: "mismatch"): void {
  const run = current;
  const state = untracked(pairing);
  if (run === null || !untracked(pairingOpen)) return;
  run.cancelled = true;
  current = null;
  run.abort?.();
  run.decide?.(false);
  if (reason === "mismatch" && "name" in state) {
    Haptics.notification("error");
    pairing.set({ step: "mismatch", name: state.name });
  } else {
    pairing.set({ step: "idle" });
  }
}

/** 看过结果，回到选择设备。 */
export function resetPairing(): void {
  if (!untracked(pairingRunning)) pairing.set({ step: "idle" });
}

/** 应用重启后接着处理上次没有走完的配对。 */
export function resumePairings(): void {
  for (const record of untracked(records)) {
    if (record.state === "paired") {
      void saveHost(record);
      continue;
    }
    const cancelled = record.state === "cancelled";
    const run: Run = { cancelled };
    const { name, fingerprint, startedAt } = record;
    const deadline = startedAt + RESULT_MS;
    if (!cancelled && untracked(pairing).step === "idle") {
      current = run;
      run.abort = () => putRecord({ ...record, state: "cancelled" });
      if (Date.now() < deadline) show(run, { step: "waiting", name, fingerprint, sas: null, deadline: startedAt + DECISION_MS });
    }
    // 令牌没有存下来，不能再问：只能看名册。
    void resultFromRoster(record, deadline).then((device) => {
      if (device !== null) return settle(run, record, device);
      dropOwn(record);
      show(run, { step: "unknown", name, fingerprint });
    });
  }
}

/** 回到前台：再连一次暂时连不上的。 */
export function retrySaved(): void {
  for (const record of untracked(records)) {
    const { fingerprint, state } = record;
    if (state === "paired" && !untracked(() => saveRefused(fingerprint))) void saveHost(record);
  }
}
