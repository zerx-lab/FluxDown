// 提交前的重复提示：哪些链接已经在下载列表里，保存位置有没有同名文件。只作提示，查不到不影响下载。
import type { Accessor } from "nsh";
import { effect, signal, untracked } from "nsh";
import type { DaemonPreflightCreateResult } from "../../../shared/protocol";
import { session } from "../../../store";
import type { NewTaskForm } from "../form";
import { listedTasks, type Lookup, probedFile, useLookup } from "../lookups";

const DELAY_MS = 350;
const NONE: ReadonlyMap<string, string> = new Map();

export interface Duplicates {
  /** 当前主机的下载列表里已有的：链接与任务 id。其他主机没有载入任务表，只有 `repeated` 可用。 */
  known: Accessor<ReadonlyMap<string, string>>;
  /** 表单里只有一个链接，并且目标主机上已经有它。 */
  repeated: Accessor<boolean>;
  /** 那个任务的 id；主机说有、但不在载入的列表里时没有。 */
  taskId: Accessor<string | undefined>;
  /** 表单里只有一个链接，并且保存位置已有同名文件。 */
  fileExists: Accessor<boolean>;
  /** 立即核对下载列表，不等停下输入。 */
  refresh(): void;
}

/** 组件体内调用。 */
export function useDuplicates(form: NewTaskForm, active: () => boolean): Duplicates {
  const listed = () => {
    const destination = form.destination();
    return !form.recordFlv() && destination.kind === "host" && destination.hostId === session.hostId();
  };
  const found = signal(NONE);
  const known = () => (listed() ? found() : NONE);
  const refresh = () =>
    untracked(() => {
      const links = form.links();
      found.set(links.length > 0 && listed() ? listedTasks(session.current().data, links.map((link) => link.url)) : NONE);
    });
  effect(() => {
    // 冷启动时先有链接、后有下载列表，连上之后要再看一遍。
    session.phase();
    form.links();
    form.destination();
    if (!active()) return;
    // 任务可能有十万条：停下输入后只看一遍，不随进度重算。
    const timer = setTimeout(refresh, DELAY_MS);
    return () => clearTimeout(timer);
  });

  const only = () => (form.files().length === 0 && form.links().length === 1 ? form.links()[0] : undefined);
  const checked: Accessor<Lookup<DaemonPreflightCreateResult>> = useLookup(
    () => {
      const link = only();
      const place = form.place();
      if (form.recordFlv() || !active() || link === undefined || form.destination().kind !== "host" || form.target.rpc() === null) return null;
      const fileName = link.fileName || (probedFile(form.probe())?.fileName ?? "");
      return { url: link.url, fileName, saveDir: place.requestDir, ...(place.route === null ? {} : { categoryRoute: place.route }) };
    },
    async (params) => {
      const rpc = untracked(() => form.target.rpc());
      if (rpc === null) throw new Error("host is not connected");
      return rpc.daemon.task.preflightCreate(params);
    },
    DELAY_MS,
  );
  const result = () => {
    const lookup = checked();
    return lookup.state === "done" ? lookup.result : null;
  };
  const taskId = () => {
    const link = only();
    return link === undefined ? undefined : known().get(link.url);
  };
  return {
    known,
    repeated: () => taskId() !== undefined || result()?.activeDuplicate === true,
    taskId,
    fileExists: () => result()?.fileConflict === true,
    refresh,
  };
}
