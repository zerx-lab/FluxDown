// 添加主机、修改主机地址与密钥的保存过程，两个面板共用。它不随面板结束：关掉面板后仍在连接，
// 再打开看到的还是同一次。面板开着时结果写在面板里，已关时用提示条说明。
// 连不上时要等十几秒才有结果，所以重新打开的面板可以直接改内容，改了就不再等那一次。
// 同一台主机、同一个新地址的保存一次接一次：最后写下的总是最后填的，同一个地址不会添加两次。
import { signal, untracked } from "nsh";
import { Haptics } from "nsh/mobile";
import type { BridgeError } from "../../bridge";
import { t } from "../../i18n";
import { router, switchHost, toast, type ToastOptions } from "../../shell";
import { drafts, type HostEntry, hosts } from "../../store";
import { parseEndpoint } from "../pairing/endpoint";
import { connectReason } from "./address";
import { recheckHost } from "./info";

/** 添加面板的草稿：填写的地址与名称，密钥不留。 */
export const ADD_DRAFT = "addHost";

/** 面板里填过的内容；密钥本身不留。 */
export interface Entered {
  /** 地址，用户填写的原样。 */
  address: string;
  /** 填了密钥。 */
  keyed: boolean;
}

interface Values {
  /** 地址，用户填写的原样。 */
  address: string;
  /** 补全了协议、端口与路径的地址。 */
  endpoint: string;
  /** 修改时的空串表示沿用已保存的密钥。 */
  accessKey: string;
  /** 先用新值真实连接，连上才保存。 */
  verify: boolean;
}

interface NewHost {
  hostId: null;
  /** 保存用的名称。 */
  name: string;
  /** 用户填写的名称，可以为空。 */
  typedName: string;
}

export type SaveRequest = Values & (NewHost | { hostId: string });

export type SaveOutcome = { host: HostEntry } | { error: BridgeError };

/** 等着一次保存有结果的面板。 */
interface Follower {
  /** 面板还开着。 */
  visible: () => boolean;
  /** 有了结果；面板已关时也会调用。 */
  settled: (outcome: SaveOutcome, request: SaveRequest) => void;
}

interface Save {
  readonly request: SaveRequest;
  /** 有结果后完成，不会拒绝。 */
  readonly done: Promise<void>;
  /** 最后打开的那个面板；它的内容改动后为 null。 */
  follower: Follower | null;
}

export interface HostSaving {
  /** 打开面板时还没有结果的那一次填的内容。 */
  readonly resumed: Entered | undefined;
  /** 面板正等着一次保存的结果。 */
  busy: () => boolean;
  /** 等的是这个面板自己提交的内容，此时不能改。 */
  locked: () => boolean;
  /** 没存下来的原因。 */
  problem: () => BridgeError | null;
  /** 内容改动后调用。 */
  edited: () => void;
  /** 还等着上一次时什么也不做。 */
  start: (request: SaveRequest) => void;
}

/** 每一台最近一次还没有结果的保存。 */
const running = new Map<string, Save>();
/** 用提示条说过没存下来的。之后存下来了，要换掉那条可能还没消失的提示。 */
const reported = new Set<string>();

/** 保存的是哪一台：修改时为主机的编号，添加时为它的地址。 */
const subjectOf = ({ hostId, endpoint }: SaveRequest): string => hostId ?? endpoint;

const enteredIn = ({ address, accessKey }: SaveRequest): Entered => ({ address, keyed: accessKey !== "" });

/** 已经用这个地址保存的主机。 */
export const hostAt = (endpoint: string): HostEntry | undefined =>
  hosts.list().find((host) => parseEndpoint(host.endpoint)?.endpoint === endpoint);

/** 组件体内调用。`subject` 是面板打开时显示的那一台：修改时为主机的编号，添加时为草稿里的地址。 */
export function useHostSave(subject: string | undefined, { visible, settled }: Follower): HostSaving {
  const problem = signal<BridgeError | null>(null);
  const awaited = signal<Save | null>(null);
  const locked = signal(false);
  const follower: Follower = {
    visible,
    settled: (outcome, request) => {
      awaited.set(null);
      locked.set(false);
      if ("error" in outcome) problem.set(outcome.error);
      settled(outcome, request);
    },
  };
  const follow = (save: Save) => {
    save.follower = follower;
    awaited.set(save);
  };
  const underway = subject === undefined ? undefined : running.get(subject);
  if (underway !== undefined) follow(underway);
  return {
    resumed: underway === undefined ? undefined : enteredIn(underway.request),
    busy: () => awaited() !== null,
    locked,
    problem,
    edited: () => {
      problem.set(null);
      const save = untracked(awaited);
      if (save === null) return;
      save.follower = null;
      awaited.set(null);
    },
    start: (request) => {
      if (untracked(awaited) !== null) return;
      problem.set(null);
      locked.set(true);
      follow(begin(request));
    },
  };
}

function begin(request: SaveRequest): Save {
  const subject = subjectOf(request);
  const before = running.get(subject)?.done;
  const run = async () => {
    await before;
    const outcome = await send(request);
    if (running.get(subject) === save) running.delete(subject);
    if ("host" in outcome) void recheckHost(outcome.host.id);
    untracked(() => {
      report(save, outcome);
      save.follower?.settled(outcome, request);
    });
  };
  const save: Save = { request, done: run(), follower: null };
  running.set(subject, save);
  return save;
}

async function send(request: SaveRequest): Promise<SaveOutcome> {
  const { endpoint, accessKey, verify } = request;
  try {
    if (request.hostId === null) {
      // 排在前面的那一次可能刚存下同一个地址。
      const saved = untracked(() => hostAt(endpoint));
      return { host: saved ?? (await hosts.add({ name: request.name, endpoint, accessKey, ...(verify ? {} : { verify }) })) };
    }
    const change = { id: request.hostId, endpoint, ...(accessKey === "" ? {} : { accessKey }), ...(verify ? { verify } : {}) };
    return { host: await hosts.update(change) };
  } catch (error) {
    return { error: error as BridgeError };
  }
}

function report({ request, follower }: Save, outcome: SaveOutcome): void {
  const { hostId } = request;
  const subject = subjectOf(request);
  const seen = follower?.visible() ?? false;
  if ("host" in outcome) {
    Haptics.notification("success");
    const corrected = reported.delete(subject);
    if (corrected || !seen) toast.show(savedToast(hostId, outcome.host));
    return;
  }
  // 同一台之后又提交过，由那一次来说；主机已被移除时，没有可再改的了。
  if (running.has(subject) || (hostId !== null && hosts.get(hostId) === undefined)) return;
  Haptics.notification("error");
  if (seen) return;
  reported.add(subject);
  toast.show(failedToast(request, outcome.error));
}

function savedToast(hostId: string | null, { id, name }: HostEntry): ToastOptions {
  if (hostId !== null) return { text: t("appHostEdited", { name }) };
  return { text: t("appAddDone", { name }), action: { label: t("mobileHostSwitchTitle"), onPress: () => void switchHost(id) } };
}

function failedToast(request: SaveRequest, error: BridgeError): ToastOptions {
  const reason = connectReason(request.hostId, error);
  const text =
    request.hostId === null
      ? t("appAddFailed", { name: request.name, reason })
      : t("appHostEditFailed", { name: hosts.name(request.hostId), reason });
  const reopen = () => {
    // 按下后这条提示随即消失，不用再换。
    reported.delete(subjectOf(request));
    if (request.hostId !== null) {
      router.present({ name: "editHost", hostId: request.hostId, retry: enteredIn(request) });
      return;
    }
    // 添加面板从草稿里取内容；期间添加了别的主机时草稿已清空，换回这一次的。
    if (drafts.read(ADD_DRAFT) === null) drafts.write(ADD_DRAFT, { address: request.address, name: request.typedName });
    router.present({ name: "addHost", purpose: "manage" });
  };
  return { tone: "error", text, action: { label: t("appHostEditAgain"), onPress: reopen } };
}
