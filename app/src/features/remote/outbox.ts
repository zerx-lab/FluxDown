// 正在下发的链接。发送不随面板关闭而中断；没有送达的内容留着，再打开面板时还在。
import { signal, untracked } from "nsh";
import { Haptics } from "nsh/mobile";
import { LOCAL_HOST_ID } from "../../bridge";
import { t } from "../../i18n";
import { dispatchInput, dispatchSequentially, entryToText, type RemoteTarget, type UrlEntry } from "../../shared/links";
import { router, toast } from "../../shell";
import { hosts, session, type TargetSession } from "../../store";
import { dispatchedText, sendTo } from "./commands";
import { failureText } from "./device";
import { readLinks } from "./links";

export interface Draft {
  text: string;
  name: string;
  saveDir: string;
}

export interface DispatchResult {
  tone: "error" | "warning";
  title: string;
  message: string;
}

export interface Delivery {
  /** 发送中是发出去的内容，结束后是没有送达的。 */
  draft: Draft;
  /** 发送结束后为 null。 */
  progress: { done: number; total: number } | null;
  result: DispatchResult | null;
}

type Outcome = Pick<Awaited<ReturnType<typeof dispatchSequentially<UrlEntry>>>, "ok" | "failed" | "uncertain" | "unsent">;

const deliveries = signal<ReadonlyMap<string, Delivery>>(new Map());
/** 正在显示下发面板的设备：结果写在面板里，不用短提示。 */
const watched = new Set<string>();

/** `key` 写法同 `Routes.device`。 */
export const deliveryOf = (key: string): Delivery | undefined => deliveries().get(key);

function put(key: string, delivery: Delivery | null): void {
  const next = new Map(untracked(deliveries));
  if (delivery === null) next.delete(key);
  else next.set(key, delivery);
  deliveries.set(next);
}

/** 放弃没有送达的内容。 */
export function forgetDelivery(key: string): void {
  if (untracked(deliveries).has(key)) put(key, null);
}

/** 面板显示期间调用，返回停止函数。 */
export function watchDelivery(key: string): () => void {
  watched.add(key);
  return () => void watched.delete(key);
}

/** 用自己的会话逐条发送：面板关闭、切换主机都不影响。 */
async function sendAll(target: RemoteTarget, entries: readonly UrlEntry[], rename: string, saveDir: string, onProgress: (done: number) => void): Promise<Outcome> {
  let local: TargetSession | null = null;
  try {
    local = await session.openTarget(LOCAL_HOST_ID, { own: true });
    const send = sendTo(local.rpc, target, saveDir);
    return await dispatchSequentially(entries, (item) => send(dispatchInput(item, rename)), new AbortController().signal, onProgress);
  } catch (reason) {
    return { ok: 0, failed: entries.map((item) => ({ item, reason })), uncertain: [], unsent: [] };
  } finally {
    void local?.close();
  }
}

export async function deliver(key: string, target: RemoteTarget, draft: Draft): Promise<void> {
  const { entries, rejected } = readLinks(draft.text);
  const total = entries.length;
  const rename = total === 1 ? draft.name.trim() : "";
  const progress = (done: number) => put(key, { draft, progress: { done, total }, result: null });
  progress(0);
  const { ok, failed, uncertain, unsent } = await sendAll(target, entries, rename, draft.saveDir, progress);

  const undelivered = new Set([...failed.map(({ item }) => item), ...uncertain, ...unsent]);
  if (undelivered.size + rejected.length === 0) {
    Haptics.notification("success");
    put(key, null);
    toast.show({ text: dispatchedText(target, ok) });
    return;
  }

  const reasons = new Set(failed.map(({ reason }) => failureText(reason)));
  if (uncertain.length > 0) reasons.add(t("dispatchDeliveryUncertain"));
  if (unsent.length > 0) reasons.add(t("appHostNotSent", { name: untracked(() => hosts.name(LOCAL_HOST_ID)) }));
  if (rejected.length > 0) reasons.add(t("appDispatchRejected", { n: rejected.length }));
  const title =
    undelivered.size === 0
      ? dispatchedText(target, ok)
      : ok > 0
        ? t("appDispatchPartial", { done: ok, left: undelivered.size })
        : t("dispatchFailed");
  const tone = failed.length + unsent.length > 0 ? "error" : "warning";
  Haptics.notification(tone);
  put(key, {
    draft: {
      text: [...entries.filter((entry) => undelivered.has(entry)).map(entryToText), ...rejected].join("\n"),
      name: rename,
      saveDir: draft.saveDir,
    },
    progress: null,
    result: { tone, title, message: [...reasons].join("\n") },
  });
  if (watched.has(key)) return;
  toast.show({
    tone: "error",
    text: t("appDispatchLeft", { device: target.name, done: ok, left: undelivered.size + rejected.length }),
    action: { label: t("appView"), onPress: () => router.present({ name: "dispatch", target: key }) },
  });
}
