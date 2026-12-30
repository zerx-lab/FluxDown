// 任务属性的读取与保存。能改什么、改了什么由 `shared` 的 taskEdit / taskEditPatch 判断，
// 这里处理别处同时的修改、断线与失败原因。
import type { Accessor } from "nsh";
import { batch, computed, effect, signal, untracked } from "nsh";
import { BridgeError } from "../../bridge";
import { toRpcError } from "../../bridge/error";
import { type MessageKey, t, translate } from "../../i18n";
import {
  hasTaskEditChanges,
  isBtUrl,
  mapEngineError,
  taskEditPatch,
  taskEditValues,
  type TaskEditValues,
} from "../../shared/downloads";
import type { TaskEditSnapshot } from "../../shared/protocol";
import { RpcError } from "../../shared/reducer";
import { lostRequestText, type PageHost, reasonOf, usePageActive, usePageHost } from "../../shell";
import type { SessionRpc } from "../../store";
import { downloadLimitOf, limitToKib } from "./rules";

export type TaskChange = Partial<TaskEditValues>;

export interface SaveFailure {
  reason: string;
  /** 打开编辑之后，别处改过同一项。 */
  conflict: boolean;
  /** 换目录时，原来的文件取不到，搬不过去。 */
  sourceMissing?: boolean;
  /** 主机拒绝的是 Cookie：原因写在它的输入框下面。 */
  cookie?: boolean;
}

const EDIT_ERRORS: Readonly<Record<string, MessageKey>> = {
  "edit-conflict": "appTaskEditConflict",
  "edit-busy": "appTaskEditBusy",
  "target-exists": "renameErrTargetExists",
  "invalid-directory": "appTaskDirInvalid",
  "shared-source-file": "appTaskDirShared",
  "source file is missing": "appTaskSourceMissing",
  "invalid-user-agent": "appTaskHeaderRejected",
  "invalid-header": "appTaskHeaderRejected",
  "too-many-headers": "appTaskHeaderRejected",
  "cookies-too-long": "appTaskCookieTooLong",
  "invalid-segments": "editThreadsInvalid",
  "field-unsupported": "taskEditUnsupported",
  "not-found": "mobileTaskGone",
};

const COOKIE_CODES = ["cookies-too-long", "invalid-cookies"];

/** 主机给出稳定错误码时写明原因，否则按协议错误说明。`host` 是请求发往的主机名，缺省为当前主机。 */
export function engineFailure(error: unknown, host?: string, table: Readonly<Record<string, MessageKey>> = EDIT_ERRORS): string {
  const key = mapEngineError(error, table);
  return key === null ? reasonOf(error, host) : translate(key);
}

/** 打开编辑之后，别处改过同一项。`latest` 是主机上此刻的属性；改的那一项不在属性里时为 null。 */
export class EditConflict extends Error {
  readonly latest: TaskEditSnapshot | null;

  constructor(latest: TaskEditSnapshot | null) {
    super("edit-conflict");
    this.latest = latest;
  }
}

const refuse = (code: string, message: string) => toRpcError(new BridgeError(code, message), "daemon.task.edit");

/**
 * 执行一次修改，成功返回 null。任务的每一种修改都从这里提交，`action` 只能用 `host` 发请求：期间当前主机可能已经换掉。
 * 断线时不发出：核心会等到重连再执行，那时用户可能已经改了主意。
 */
export async function submit(
  host: PageHost,
  action: () => Promise<unknown>,
  table?: Readonly<Record<string, MessageKey>>,
): Promise<SaveFailure | null> {
  // 等答复期间这台主机可能被移除，名字先记下。
  const name = untracked(host.name);
  try {
    if (untracked(() => host.data.readonly())) throw new BridgeError("unavailable", "host is not connected");
    await action();
    return null;
  } catch (error) {
    if (error instanceof EditConflict) return { reason: t("appTaskEditConflict"), conflict: true };
    return {
      reason: lostRequestText(error, name) ?? engineFailure(error, name, table),
      conflict: false,
      sourceMissing: mapEngineError(error, EDIT_ERRORS) === "appTaskSourceMissing",
      cookie: error instanceof Error && COOKIE_CODES.some((code) => error.message.includes(code)),
    };
  }
}

type TaskCalls = SessionRpc["daemon"]["task"];

/** 主机返回的请求头没有固定次序，比较前先排序。 */
const canonical = (value: unknown): string =>
  JSON.stringify(value instanceof Object && !Array.isArray(value) ? Object.entries(value).sort() : value);

/** 两份属性在 `change` 涉及的项上是否不同。 */
const differs = (change: TaskChange, left: TaskChange, right: TaskChange): boolean =>
  (Object.keys(change) as (keyof TaskEditValues)[]).some((field) => canonical(left[field]) !== canonical(right[field]));

async function sendPatch(calls: TaskCalls, snapshot: TaskEditSnapshot, change: TaskChange): Promise<void> {
  const now = taskEditValues(snapshot);
  const patch = taskEditPatch(snapshot, { ...now, ...change });
  if (hasTaskEditChanges(patch)) await calls.edit(patch);
  // 规则会略去此刻不能改的项，例如任务刚在别处继续下载；不能当成已经保存。
  else if (differs(change, change, now)) throw refuse("conflict", "field-unsupported");
}

/** 以 `before` 为基线提交。别处同时改了别的项时换用新版本号再提交一次；改的是同一项则以冲突拒绝。 */
async function saveChange(calls: TaskCalls, before: TaskEditSnapshot, change: TaskChange): Promise<void> {
  try {
    await sendPatch(calls, before, change);
  } catch (error) {
    if (!(error instanceof RpcError) || !error.message.includes("edit-conflict")) throw error;
    const latest = await calls.editInfo({ taskId: before.taskId });
    if (differs(change, taskEditValues(before), taskEditValues(latest))) throw new EditConflict(latest);
    await sendPatch(calls, latest, change);
  }
}

/**
 * 改一个任务的属性，如刚建好的任务。`rpc` 属于任务所在的主机，不必是当前主机。
 * 失败时抛出，原因用 `engineFailure` 取。
 */
export async function editTask(rpc: SessionRpc, taskId: string, change: TaskChange): Promise<void> {
  const calls = rpc.daemon.task;
  await saveChange(calls, await calls.editInfo({ taskId }), change);
}

/** 单个任务的下载限速（字节 / 秒），0 为不限。`opened` 是打开编辑时的值；为 null 时不比较，直接覆盖。 */
export function saveLimit(host: PageHost, taskId: string, bytesPerSecond: number, opened: number | null): Promise<SaveFailure | null> {
  const kib = limitToKib(bytesPerSecond);
  const moved = (now: number) => opened !== null && limitToKib(now) !== limitToKib(opened);
  return submit(host, async () => {
    const dto = host.data.peekTask(taskId);
    if (dto === undefined) throw refuse("notFound", "not-found");
    const calls = host.rpc.daemon.task;
    if (isBtUrl(dto.url)) {
      // 种子任务的限速另存一处，不在属性的版本号里，只能与任务表比较。
      if (moved(downloadLimitOf(dto))) throw new EditConflict(null);
      await calls.setBtLimits({ taskId, downloadLimitBps: kib * 1024 });
      return;
    }
    const latest = await calls.editInfo({ taskId });
    if (moved(latest.properties.downloadLimitBps)) throw new EditConflict(latest);
    await saveChange(calls, latest, { downloadLimitKib: kib });
  });
}

export interface Editable {
  /** 可编辑的属性；还没取到时为 null。 */
  snapshot: Accessor<TaskEditSnapshot | null>;
  /** 取不到的原因。 */
  failure: Accessor<string | null>;
  reload: () => void;
  /** 成功返回 null。`opened` 是打开编辑时的属性，别处改过同一项就以冲突返回；为 null 时以此刻的为准，直接覆盖。 */
  save: (change: TaskChange, opened: TaskEditSnapshot | null) => Promise<SaveFailure | null>;
}

/** 在组件体内调用。主机上的属性变化后自动重新取，进度变化不算。 */
export function useEditable(taskId: () => string): Editable {
  const host = usePageHost();
  const calls = host.rpc.daemon.task;
  const snapshot = signal<TaskEditSnapshot | null>(null);
  const failure = signal<string | null>(null);
  const kicks = signal(0);
  const active = usePageActive();
  const version = computed(() => {
    const dto = host.data.task(taskId());
    return dto && JSON.stringify([dto.taskId, dto.url, dto.fileName, dto.saveDir, dto.proxyUrl, dto.completedAt, dto.properties]);
  });
  effect(() => {
    kicks();
    if (version() === undefined || !active() || host.data.readonly()) return;
    let alive = true;
    calls.editInfo({ taskId: untracked(taskId) }).then(
      (next) => {
        if (!alive) return;
        batch(() => {
          snapshot.set(next);
          failure.set(null);
        });
      },
      (error: unknown) => {
        if (alive) failure.set(engineFailure(error, untracked(host.name)));
      },
    );
    return () => {
      alive = false;
    };
  });
  const reload = () => kicks.set(untracked(kicks) + 1);
  return {
    snapshot,
    failure,
    reload,
    save: (change, opened) =>
      submit(host, async () => {
        const before = opened ?? untracked(snapshot) ?? (await calls.editInfo({ taskId: untracked(taskId) }));
        try {
          await saveChange(calls, before, change);
        } catch (error) {
          // 接着就可能选「用最新的」或「用我的」，不等重新取回。
          if (error instanceof EditConflict && error.latest !== null) snapshot.set(error.latest);
          throw error;
        } finally {
          // 线程数与请求头不在任务表里，改完只能重新取。
          reload();
        }
      }),
  };
}
