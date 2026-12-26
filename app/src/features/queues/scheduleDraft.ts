// 定时的草稿：启动、停止时刻与星期一起提交。逐项写入的话，只写了启动时刻的那一会儿，主机会把队列启动起来。
// 草稿按主机与队列留着，离开这一页时不询问，回来还能接着改。
import type { Accessor } from "nsh";
import { cleanup, computed, effect, signal, untracked } from "nsh";
import { t } from "../../i18n";
import { router, toast } from "../../shell";
import { daemonField, session } from "../../store";
import { isWide } from "../../ui";
import type { QueueEditor } from "./editor";
import { isScheduleEmpty, type Schedule, scheduleChanged } from "./model";

const drafts = signal<ReadonlyMap<string, Schedule>>(new Map());

const OFF: Schedule = { scheduleEnabled: false, scheduleStart: "", scheduleStop: "", scheduleDays: 0 };

export interface ScheduleDraft {
  /** 草稿；没有改动时是主机上的定时。 */
  value: Accessor<Schedule>;
  /** 有没保存的改动。只打开了开关、还没选时刻不算。 */
  unsaved: Accessor<boolean>;
  saving: Accessor<boolean>;
  /** 打开后从草稿开始；关闭立即生效，并放弃草稿。 */
  toggle: (on: boolean) => void;
  change: (patch: Partial<Schedule>) => void;
  save: () => Promise<void>;
  discard: () => void;
}

/** 在队列页的组件体内调用。 */
export function useScheduleDraft(editor: QueueEditor, queueId: string, hostId: string): ScheduleDraft {
  const key = `${hostId}/${queueId}`;
  const draft = computed(() => drafts().get(key));
  const stored = (): Schedule => editor.queue() ?? OFF;
  const value = () => draft() ?? stored();
  const unsaved = computed(() => {
    const current = draft();
    return current !== undefined && editor.queue() !== undefined && scheduleChanged(current, stored());
  });
  const saving = signal(false);
  const put = (next: Schedule | null) =>
    drafts.update((all) => {
      const copy = new Map(all);
      if (next === null) copy.delete(key);
      else copy.set(key, next);
      return copy;
    });

  // 换主机后读不到原来的队列，沿用换之前的结论。
  let pending = false;
  effect(() => {
    if (editor.queue() !== undefined) pending = unsaved();
  });
  const wide = untracked(isWide);
  cleanup(() =>
    untracked(() => {
      // 窗口宽窄变化只是重建视图；正在保存的由 `editor` 说明结果。
      if (isWide() !== wide || saving() || draft() === undefined) return;
      const sameHost = session.hostId() === hostId;
      const deleted = sameHost && daemonField("queues") !== undefined && editor.queue() === undefined;
      if (!pending || deleted) {
        put(null);
        return;
      }
      toast.show({
        text: t("appQueueScheduleUnsaved", { name: editor.label() }),
        action: sameHost ? { label: t("mobileGeneralKeepEditing"), onPress: () => router.open({ name: "queue", queueId }) } : undefined,
      });
    }),
  );

  const change = (patch: Partial<Schedule>) => {
    const { scheduleEnabled, scheduleStart, scheduleStop, scheduleDays } = untracked(value);
    put({ scheduleEnabled, scheduleStart, scheduleStop, scheduleDays, ...patch });
  };

  return {
    value,
    unsaved,
    saving,
    change,
    toggle(on) {
      if (on) {
        change({ scheduleEnabled: true });
        return;
      }
      put(null);
      if (untracked(stored).scheduleEnabled) void editor.save({ scheduleEnabled: false });
    },
    async save() {
      const next = untracked(draft);
      if (next === undefined || isScheduleEmpty(next) || saving()) return;
      saving.set(true);
      const saved = await editor.save(next);
      saving.set(false);
      if (saved) put(null);
    },
    discard: () => put(null),
  };
}
