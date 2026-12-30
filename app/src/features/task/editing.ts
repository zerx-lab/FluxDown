// 就地编辑：正在编辑哪一项、写到一半的内容，以及保存的结果。
import type { Signal } from "nsh";
import { batch, cleanup, computed, effect, signal, untracked } from "nsh";
import { Haptics } from "nsh/mobile";
import { type MessageKey, t } from "../../i18n";
import { TASK_STATUS, type TaskEditSnapshot } from "../../shared/protocol";
import { toast, usePageHost, usePageState, useUnsaved } from "../../shell";
import { animateNextUpdate } from "../../theme";
import type { Editable, SaveFailure } from "./edit";
import { downloadLimitOf, noticeName } from "./rules";

/** 就地编辑的几项与它们那一行的名称。 */
export const EDIT_TITLES = {
  link: "downloadUrl",
  limit: "speedLimitTitle",
  threads: "configuredThreads",
  proxy: "taskProxy",
  tags: "taskEditTags",
  request: "taskEditHeaders",
} as const satisfies Record<string, MessageKey>;

export type EditKey = keyof typeof EDIT_TITLES;

const KEYS = Object.keys(EDIT_TITLES) as EditKey[];

/** 展开在它自己那一行，或失败横幅下面。 */
export type EditPlace = "row" | "banner";

/** 打开编辑那一刻主机上的值。输入从它开始，保存时据此发现别处的修改。 */
export interface Opened {
  /** 还没取到时为 null；换链接与限速不依赖它，仍能打开。 */
  snapshot: TaskEditSnapshot | null;
  /** 任务表里的下载限速（字节 / 秒）；种子任务的限速不在 `snapshot` 里。 */
  limit: number;
}

interface Edit {
  opened: Opened;
  /** 改过的输入，按名称；改回原值的不在里面。 */
  input: Readonly<Record<string, unknown>>;
}

export interface Draft<T> {
  value: () => T;
  set: (value: T) => void;
}

export interface EditSlot {
  /** `key` 正在编辑，并且展开在 `place`。同一页只展开一项。 */
  shows: (key: EditKey, place?: EditPlace) => boolean;
  open: (key: EditKey, place?: EditPlace) => void;
  /** 收起并丢掉输入；已经改为编辑另一项时，那一项不动。 */
  close: (key: EditKey) => void;
  /** 丢掉输入，从主机上此刻的值重新开始。 */
  restart: (key: EditKey) => void;
  opened: (key: EditKey) => Opened;
  /** 一个输入框的内容，没改过时是 `initial`。切换分段、转屏后仍在，收起就丢掉。 */
  draft: <T>(key: EditKey, field: string, initial: () => T) => Draft<T>;
  /** 保存还没有结果。放在页上：切换分段或转屏会重建编辑区。 */
  saving: (key: EditKey) => Signal<boolean>;
}

/** 在页面组件体内调用。没保存的内容统一在这里登记：编辑区随分段切换卸下之后，里面的内容还在。 */
export function useEditSlot(taskId: () => string, editable: Editable): EditSlot {
  const { data } = usePageHost();
  const current = usePageState<{ key: EditKey; place: EditPlace } | null>("editing", () => null);
  const edits = usePageState<Readonly<Partial<Record<EditKey, Edit>>>>("editing.inputs", () => ({}));
  const saving = Object.fromEntries(KEYS.map((key) => [key, usePageState(`editing.saving.${key}`, () => false)])) as Record<
    EditKey,
    Signal<boolean>
  >;

  const put = (key: EditKey, edit?: Edit) => edits.update((all) => ({ ...all, [key]: edit }));
  const fresh = (): Edit =>
    untracked(() => {
      const dto = data.task(taskId());
      return { opened: { snapshot: editable.snapshot(), limit: dto === undefined ? 0 : downloadLimitOf(dto) }, input: {} };
    });
  const shows = (key: EditKey, place: EditPlace = "row") => current()?.key === key && current()?.place === place;
  const touched = (key: EditKey) => Object.keys(edits()[key]?.input ?? {}).length > 0;

  const unsaved = () => KEYS.filter((key) => touched(key) && !saving[key]());
  useUnsaved(
    () => unsaved().length > 0,
    () =>
      unsaved()
        .map((key) => t(EDIT_TITLES[key]))
        .join(t("appListSeparator")),
  );

  const status = computed(() => data.task(taskId())?.status);
  effect(() => {
    const now = status();
    untracked(() =>
      batch(() => {
        const editing = current();
        if (now === TASK_STATUS.completed) {
          // 完成后只有标签还能改，写到一半的别的内容没有地方提交。
          edits.update(({ tags }) => ({ tags }));
          if (editing !== null && editing.key !== "tags") current.set(null);
        } else if (now !== TASK_STATUS.error && editing?.place === "banner") {
          // 横幅随失败一起消失：挪到它自己那一行接着编辑。
          current.set({ ...editing, place: "row" });
        }
      }),
    );
  });

  return {
    shows,
    open: (key, place) => {
      if (untracked(() => shows(key, place))) return;
      animateNextUpdate();
      batch(() => {
        // 写过内容的仍以当初的值为准：期间别处改过，保存时会问。
        if (!untracked(() => touched(key))) put(key, fresh());
        current.set({ key, place: place ?? "row" });
      });
    },
    close: (key) => {
      const showing = untracked(current)?.key === key;
      if (showing) animateNextUpdate();
      batch(() => {
        put(key);
        if (showing) current.set(null);
      });
    },
    restart: (key) => put(key, fresh()),
    opened: (key) => (edits()[key] ?? fresh()).opened,
    draft: <T>(key: EditKey, field: string, initial: () => T): Draft<T> => ({
      value: () => {
        const input = edits()[key]?.input ?? {};
        return field in input ? (input[field] as T) : initial();
      },
      set: (value) => {
        const edit = untracked(edits)[key];
        // 收起之后才到的内容不要。
        if (edit === undefined) return;
        const input = { ...edit.input, [field]: value };
        if (value === untracked(initial)) delete input[field];
        put(key, { ...edit, input });
      },
    }),
    saving: (key) => saving[key],
  };
}

export interface SavingOptions {
  taskId: () => string;
  /** 保存的是哪一项，写在提示条里。 */
  what: MessageKey;
  busy?: Signal<boolean>;
  /** 由面板给出：还开着；正在退场的不算。 */
  open?: () => boolean;
}

export interface Saving {
  busy: () => boolean;
  /** 上一次没有保存的结果。 */
  failure: () => SaveFailure | null;
  clear: () => void;
  /** 提交一次，返回是否成功。上一次还没有结果时什么也不做。 */
  run: (save: () => Promise<SaveFailure | null>) => Promise<boolean>;
}

/** 在组件体内调用。离开不会取消已经发出的保存：没有成功而原处已经看不到时，用提示条说明。 */
export function useSaving({ taskId, what, busy = signal(false), open = () => true }: SavingOptions): Saving {
  const { data } = usePageHost();
  const failure = signal<SaveFailure | null>(null);
  let gone = false;
  cleanup(() => {
    gone = true;
  });
  return {
    busy,
    failure,
    clear: () => failure.set(null),
    run: async (save) => {
      if (untracked(busy)) return false;
      const task = untracked(() => data.taskView(taskId()));
      batch(() => {
        busy.set(true);
        failure.set(null);
      });
      const result = await save();
      batch(() => {
        busy.set(false);
        failure.set(result);
      });
      if (result === null) return true;
      Haptics.notification("error");
      if (gone || !untracked(open)) {
        // 断线时不知道有没有生效，所以只写原因，不断言「没有保存」。
        const { reason } = result;
        const text = task === undefined ? reason : t("appTaskLeftFailed", { name: noticeName(task.name || task.url), what: t(what), reason });
        toast.show({ tone: "error", text });
      }
      return false;
    },
  };
}

export interface SaverOptions extends SavingOptions {
  /** 提交一次；`force` 为真时不管别处的修改，直接覆盖。 */
  submit: (force: boolean) => Promise<SaveFailure | null>;
  /** 丢掉输入，从主机上此刻的值重新开始。 */
  reset: () => void;
  done: () => void | Promise<void>;
}

export interface Saver {
  busy: () => boolean;
  /** 上一次没有保存的原因。 */
  error: () => string | null;
  /** 原因说的是 Cookie 那一项。 */
  cookieError: () => boolean;
  /** 别处改过同一项，等用户选用哪一份。 */
  conflict: () => boolean;
  save: () => void;
  useMine: () => void;
  useLatest: () => void;
}

/** 按「保存」提交的编辑；别处改过同一项时由用户选用哪一份。 */
export function useSaver({ submit, reset, done, ...options }: SaverOptions): Saver {
  const saving = useSaving(options);
  const run = async (force: boolean) => {
    if (await saving.run(() => submit(force))) await done();
  };
  const conflict = () => saving.failure()?.conflict === true;
  return {
    busy: saving.busy,
    error: () => (conflict() ? t("appTaskConflictAsk") : (saving.failure()?.reason ?? null)),
    cookieError: () => saving.failure()?.cookie === true,
    conflict,
    save: () => void run(false),
    useMine: () => void run(true),
    useLatest: () => {
      saving.clear();
      reset();
    },
  };
}
