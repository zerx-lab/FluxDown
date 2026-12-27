// 把链接逐个发给可下发的设备。每个「设备 + 链接」只有一种结果：送到了、确定没有送到、无法确认、停止时还没发。都不自动重发。
import type { BridgeError } from "../../../bridge";
import { t } from "../../../i18n";
import { dispatchSequentially } from "../../../shared/links";
import { transportError } from "../../../shared/reducer";
import { hostErrorText } from "../../../shell";
import { hosts, type SessionRpc, type TargetSession } from "../../../store";
import { sendTo } from "../../remote/commands";
import { failureText } from "../../remote/device";
import { answered, openInTime } from "../deadline";
import { type DeviceTarget, senderReason } from "../destinations";
import type { BatchItem } from "./types";

/** 由 `device.via` 发给 `device`。 */
export interface DispatchJob {
  device: DeviceTarget;
  items: readonly BatchItem[];
}

export interface DispatchOptions {
  /** 中止后立即返回：正在等回执的算无法确认，后面的不再发。 */
  signal?: AbortSignal;
  /** 全部设备合计已处理的「设备 + 链接」数。 */
  onProgress?: (done: number) => void;
  /** 连上了发出方，链接即将发出。 */
  onSending?: () => void;
}

export interface Dispatched {
  /** 设备的 `value`。 */
  target: string;
  key: string;
}

export interface DispatchResult {
  sent: Dispatched[];
  /** 确定没有送到；`reason` 可以直接显示。 */
  failed: (Dispatched & { reason: string })[];
  /** 发出去了，但不知道对方有没有收到。 */
  uncertain: Dispatched[];
  /** 因为中止而没有发。 */
  unsent: Dispatched[];
}

const NOTHING: DispatchResult = { sent: [], failed: [], uncertain: [], unsent: [] };

/** 不拒绝：连不上发出方时，交给它的全部算没有送到。 */
export async function dispatchToDevices(
  jobs: readonly DispatchJob[],
  { signal = new AbortController().signal, onProgress = () => {}, onSending = () => {} }: DispatchOptions = {},
): Promise<DispatchResult> {
  let done = 0;
  const context: Context = {
    named: jobs.length > 1,
    signal,
    stopped: whenStopped(signal),
    onSending,
    advance(count) {
      done += count;
      onProgress(done);
    },
  };
  const senders = [...new Set(jobs.map(({ device }) => device.via))];
  return merge(await Promise.all(senders.map((hostId) => sendFrom(context, hostId, jobs.filter(({ device }) => device.via === hostId)))));
}

interface Context {
  /** 发给几台设备时，原因里要写明是哪一台。 */
  named: boolean;
  signal: AbortSignal;
  stopped: Promise<never>;
  onSending(): void;
  advance(count: number): void;
}

async function sendFrom(context: Context, hostId: string, jobs: readonly DispatchJob[]): Promise<DispatchResult> {
  const { signal, stopped } = context;
  // 单独开一条：发送期间换主机不会断开。
  const opening = openInTime(hostId, { own: true });
  let sender: TargetSession;
  try {
    sender = await Promise.race([opening, stopped]);
  } catch (error) {
    const all = jobs.flatMap(({ device, items }) => items.map(({ key }): Dispatched => ({ target: device.value, key })));
    if (signal.aborted) {
      void opening.then((late) => late.close(), () => {});
      return { ...NOTHING, unsent: all };
    }
    context.advance(all.length);
    const reason = senderReason(hostId, hostErrorText(hostId, error as BridgeError));
    return { ...NOTHING, failed: all.map((pair) => ({ ...pair, reason })) };
  }
  context.onSending();
  try {
    // 一台没有回应时不耽误其他几台。
    return merge(await Promise.all(jobs.map((job) => dispatch(context, sender.rpc, job))));
  } finally {
    void sender.close();
  }
}

async function dispatch(context: Context, rpc: SessionRpc, { device, items }: DispatchJob): Promise<DispatchResult> {
  const deliver = sendTo(rpc, device, items[0]?.request.saveDir ?? "");
  const { failed, uncertain, unsent } = await dispatchSequentially(
    items,
    ({ request, nameIsHint }) =>
      Promise.race([answered(deliver({ url: request.url, fileName: request.fileName ?? "", nameIsHint })), context.stopped]),
    context.signal,
    () => context.advance(1),
  );
  const pair = ({ key }: BatchItem): Dispatched => ({ target: device.value, key });
  const describe = (error: unknown) => {
    const reason = failureText(error, hosts.name(device.via));
    return context.named ? t("appBatchDeviceReason", { device: device.name, reason }) : reason;
  };
  const missed = new Set<BatchItem>([...failed.map(({ item }) => item), ...uncertain, ...unsent]);
  return {
    sent: items.filter((item) => !missed.has(item)).map(pair),
    failed: failed.map(({ item, reason }) => ({ ...pair(item), reason: describe(reason) })),
    uncertain: uncertain.map(pair),
    unsent: unsent.map(pair),
  };
}

/** `signal` 中止时拒绝。用「没有等到回执」的错误，正在发的那一条才会归为无法确认。 */
function whenStopped(signal: AbortSignal): Promise<never> {
  const stopped = new Promise<never>((_, reject) => {
    signal.addEventListener("abort", () => reject(transportError("dispatch stopped", "timeout", "receiptLost")), { once: true });
  });
  // 中止时可能没有谁在等。
  stopped.catch(() => {});
  return stopped;
}

const merge = (results: readonly DispatchResult[]): DispatchResult => ({
  sent: results.flatMap((result) => result.sent),
  failed: results.flatMap((result) => result.failed),
  uncertain: results.flatMap((result) => result.uncertain),
  unsent: results.flatMap((result) => result.unsent),
});
