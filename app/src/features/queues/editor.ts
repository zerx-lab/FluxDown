// 一个队列的编辑：每项改动立即生效并逐个写到主机，失败时恢复原值并记下原因。
// `daemon.queue.update` 与 `schedule` 都要带齐全部字段，所以写入必须排队，后一次带上前一次的结果。
import type { Accessor } from "nsh";
import { batch, cleanup, computed, signal, untracked } from "nsh";
import { t } from "../../i18n";
import type { QueueDto } from "../../shared/protocol";
import { reasonOf, toast } from "../../shell";
import { daemonField, hosts, session } from "../../store";
import { labelOf } from "./text";

/** 主机接受后、快照推到之前，界面继续显示新值的时间。 */
const CONFIRM_MS = 2000;

const SCHEDULE_KEYS = ["scheduleEnabled", "scheduleStart", "scheduleStop", "scheduleDays"] as const;

export type QueuePatch = Partial<Omit<QueueDto, "queueId" | "position" | "isRunning">>;

export interface QueueEditor {
  /** 主机上的队列加上还没写回的改动；已被删除，或换了主机时为 `undefined`。 */
  queue: Accessor<QueueDto | undefined>;
  /** 队列名；队列读不到以后仍是最后的名字。 */
  label: () => string;
  /** 某项最近一次没有保存成功的原因；再次修改后消失。 */
  error: (key: keyof QueuePatch) => string | null;
  /** 返回是否保存成功；不拒绝。 */
  save: (patch: QueuePatch) => Promise<boolean>;
}

/** 在组件体内调用。`hostId` 是打开这个队列时的主机；之后换了主机，改动不会写到新主机上。 */
export function createQueueEditor(queueId: string, hostId: string): QueueEditor {
  let label = "";
  /** 界面已经离开，失败的原因只能用提示条说明。 */
  let left = false;
  cleanup(() => {
    left = true;
  });
  const sameHost = () => session.hostId() === hostId;
  const edits = signal<QueuePatch>({});
  const errors = signal<Partial<Record<keyof QueuePatch, string>>>({});
  const read = (): QueueDto | undefined => {
    if (!sameHost()) return undefined;
    const stored = daemonField("queues")?.find((item) => item.queueId === queueId);
    if (stored === undefined) return undefined;
    label = labelOf(stored);
    return { ...stored, ...edits() };
  };
  const queue = computed(read);
  let tail: Promise<unknown> = Promise.resolve();

  /** 去掉这次改动；期间又改过的项留给后一次。 */
  const drop = (patch: QueuePatch) =>
    edits.update((all) =>
      Object.fromEntries(Object.entries(all).filter(([key, value]) => !(key in patch) || patch[key as keyof QueuePatch] !== value)),
    );

  const fail = (patch: QueuePatch, reason: string): false => {
    batch(() => {
      drop(patch);
      errors.update((all) => ({ ...all, ...Object.fromEntries(Object.keys(patch).map((key) => [key, reason])) }));
    });
    if (left || !untracked(sameHost)) toast.show({ tone: "error", text: reason });
    return false;
  };

  const send = async (patch: QueuePatch): Promise<boolean> => {
    // 离开页面时提交的最后一次改动在卸载之后才写，那时 `queue` 已不再更新。
    const current = untracked(read);
    if (current === undefined) {
      const reason = untracked(() =>
        sameHost() ? t("appQueueGone") : t("appQueueHostChanged", { host: hosts.name(session.hostId()), name: label }),
      );
      return fail(patch, reason);
    }
    const { queue: rpc } = session.rpc.daemon;
    const keys = Object.keys(patch) as (keyof QueuePatch)[];
    const isSchedule = (key: string) => (SCHEDULE_KEYS as readonly string[]).includes(key);
    try {
      if (keys.some((key) => !isSchedule(key))) {
        const { name, speedLimitKbps, uploadLimitKbps, maxConcurrent, defaultSaveDir, defaultSegments, defaultUserAgent } = current;
        await rpc.update({
          queueId,
          name,
          speedLimitKbps,
          uploadLimitKbps,
          maxConcurrent,
          defaultSaveDir,
          defaultSegments,
          defaultUserAgent,
        });
      }
      if (keys.some(isSchedule)) {
        await rpc.schedule({
          queueId,
          enabled: current.scheduleEnabled,
          startTime: current.scheduleStart,
          stopTime: current.scheduleStop,
          days: current.scheduleDays,
        });
      }
    } catch (error) {
      return fail(patch, reasonOf(error, untracked(() => hosts.name(hostId))));
    }
    setTimeout(() => drop(patch), CONFIRM_MS);
    return true;
  };

  return {
    queue,
    label: () => label,
    error: (key) => errors()[key] ?? null,
    save(patch) {
      batch(() => {
        edits.update((all) => ({ ...all, ...patch }));
        errors.update((all) => Object.fromEntries(Object.entries(all).filter(([key]) => !(key in patch))));
      });
      const result = tail.then(() => send(patch));
      tail = result;
      return result;
    },
  };
}
