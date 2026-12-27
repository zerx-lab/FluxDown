// 一台主机的同步数据：范围、待处理、变更记录，以及改动的即时显示与失败回滚。
// 主机没有单独的「范围已变」事件，任何变化都会换掉快照里的 `sync`，以它作为重新读取的信号。
import type { Accessor } from "nsh";
import { cleanup, effect, signal, untracked } from "nsh";
import { Haptics } from "nsh/mobile";
import { t } from "../../i18n";
import type { SyncStatusDto } from "../../shared/protocol";
import { lostRequestText, type PageHost, toast, usePageHost } from "../../shell";
import { hosts, session } from "../../store";
import { accountErrorText } from "../account/form";

const OFF: SyncStatusDto = { enabled: false, revision: 0, dirtyKeys: [], lastError: null };
/** 主机接受后、推送到达之前，界面继续显示新值的时间。 */
const CONFIRM_MS = 2000;

export interface Resource<T> {
  /** 还没读到时为 null；断线时留着最后一份。 */
  data: Accessor<T | null>;
  /** 最近一次读取失败的原因。 */
  error: Accessor<string | null>;
  /** 完成时，数据不早于这次调用；不拒绝。 */
  reload: () => Promise<void>;
  /** 在组件里调用一次：`visible` 期间随同步状态更新。 */
  follow: (visible: Accessor<boolean>) => void;
}

interface Loaded<T> {
  account: string;
  data: T | null;
  error: string | null;
}

/** 换了账号，旧数据不能再显示。 */
export const accountId = (host: PageHost): string | null => host.data.agentField("session")?.user.id ?? null;

function createResource<T>(host: PageHost, fetch: () => Promise<T>): Resource<T> {
  const loaded = signal<Loaded<T> | null>(null);
  let running: Promise<void> | null = null;
  let queued: Promise<void> | null = null;

  const current = () => {
    const value = loaded();
    return value !== null && value.account === accountId(host) ? value : null;
  };
  const load = async () => {
    const account = untracked(() => accountId(host));
    if (account === null) return;
    let next: Loaded<T>;
    try {
      next = { account, data: await fetch(), error: null };
    } catch (error) {
      next = { account, data: untracked(current)?.data ?? null, error: accountErrorText(error) };
    }
    if (untracked(() => accountId(host)) === account) loaded.set(next);
  };
  // 正在读时再要求一次，就在读完后补读，连续的推送因此最多多读一次。
  const reload = (): Promise<void> => {
    if (running === null) {
      running = load().finally(() => {
        running = null;
      });
      return running;
    }
    queued ??= running.then(() => {
      queued = null;
      return reload();
    });
    return queued;
  };

  return {
    data: () => current()?.data ?? null,
    error: () => current()?.error ?? null,
    reload,
    follow(visible) {
      effect(() => {
        host.data.agentField("sync");
        if (visible() && accountId(host) !== null && !host.data.readonly()) untracked(() => void reload());
      });
    },
  };
}

type SyncRpc = PageHost["rpc"]["agent"]["sync"];

export interface SyncData {
  readonly host: PageHost;
  status: () => SyncStatusDto;
  signedIn: () => boolean;
  syncing: () => boolean;
  scope: Resource<Awaited<ReturnType<SyncRpc["scope"]>>>;
  pending: Resource<Awaited<ReturnType<SyncRpc["pending"]>>>;
  history: Resource<Awaited<ReturnType<SyncRpc["history"]>>>;
  /** 主机答应清除凭据时的 `lastSyncedAtUnixMs`：之后没有完成过同步，云端就还没清掉。 */
  clearedAt: number | null | undefined;
}

const opened = new WeakMap<PageHost["data"], SyncData>();

function syncData(host: PageHost): SyncData {
  const known = opened.get(host.data);
  if (known !== undefined) return known;
  const { sync } = host.rpc.agent;
  const status = () => host.data.agentField("sync") ?? OFF;
  const signedIn = () => Boolean(host.data.agentField("session"));
  const created: SyncData = {
    host,
    status,
    signedIn,
    syncing: () => signedIn() && status().enabled,
    scope: createResource(host, () => sync.scope()),
    pending: createResource(host, () => sync.pending()),
    history: createResource(host, () => sync.history()),
    clearedAt: undefined,
  };
  opened.set(host.data, created);
  return created;
}

/** 页面所属主机的同步数据，各页共用一份。在组件体内调用。 */
export const useSync = (): SyncData => syncData(usePageHost());

// 以下供不随主机重建的界面（设置首页、手机设置里的云同步标记）只读使用：换主机后跟着显示新主机的。
const current = (): SyncData => {
  const { hostId, data, rpc, settings } = session.current();
  return syncData({ hostId, data, rpc, settings, name: () => hosts.name(hostId) });
};
export const syncStatus = (): SyncStatusDto => current().status();
export const syncing = (): boolean => current().syncing();
export const scope: Pick<SyncData["scope"], "data" | "follow"> = {
  data: () => current().scope.data(),
  follow(visible) {
    effect(() => current().scope.follow(visible));
  },
};

export interface EditsOptions {
  /** 换一种说法；默认用账户的共用错误文案。 */
  describe?: (error: unknown) => string;
  /** 面板给出：是否还开着。 */
  open?: () => boolean;
}

/** 一页里各行的改动：先显示新值，失败时恢复原值并在那一行写明原因；界面已经不在时用短提示说明。 */
export interface Edits {
  /** 行上该显示的值。 */
  value: (row: string, actual: boolean) => boolean;
  error: (row: string) => string | null;
  /** 内容改过，旧错误不再成立。 */
  clear: (row: string) => void;
  busy: (row: string) => boolean;
  /** 有任何一行正在提交。 */
  pending: () => boolean;
  /** 页面或面板已经关闭。 */
  gone: () => boolean;
  /** 把一行改成 `next`；`confirm` 等到主机的数据跟上，缺省等推送到达。返回是否成功，不拒绝。 */
  set: (row: string, next: boolean, work: () => Promise<unknown>, confirm?: () => Promise<void>) => Promise<boolean>;
  /** 执行没有开关值的动作。 */
  run: (row: string, work: () => Promise<unknown>) => Promise<boolean>;
  /** 只为这个界面读取：关闭后失败不用再提。 */
  load: (row: string, work: () => Promise<unknown>) => Promise<boolean>;
}

const without = <T>(record: Readonly<Record<string, T>>, row: string): Record<string, T> =>
  Object.fromEntries(Object.entries(record).filter(([key]) => key !== row));

/** 在组件体内调用。 */
export function createEdits(host: PageHost, { describe = accountErrorText, open = () => true }: EditsOptions = {}): Edits {
  const values = signal<Readonly<Record<string, { next: boolean }>>>({});
  const errors = signal<Readonly<Record<string, string>>>({});
  const working = signal<Readonly<Record<string, true>>>({});
  let removed = false;
  cleanup(() => {
    removed = true;
  });
  const gone = () => removed || !untracked(open);

  const attempt = async (row: string, work: () => Promise<unknown>, tell: boolean) => {
    if (row in untracked(working)) return false;
    working.update((all) => ({ ...all, [row]: true }));
    errors.update((all) => without(all, row));
    try {
      await work();
      return true;
    } catch (error) {
      if (!gone()) {
        errors.update((all) => ({ ...all, [row]: describe(error) }));
        Haptics.notification("error");
      } else if (tell) {
        const name = host.name();
        toast.show({ tone: "error", text: lostRequestText(error, name) ?? t("appSyncLeftFailed", { host: name, reason: describe(error) }) });
        Haptics.notification("error");
      }
      return false;
    } finally {
      working.update((all) => without(all, row));
    }
  };
  const run = (row: string, work: () => Promise<unknown>) => attempt(row, work, true);

  return {
    value: (row, actual) => values()[row]?.next ?? actual,
    error: (row) => errors()[row] ?? null,
    clear: (row) => errors.update((all) => without(all, row)),
    busy: (row) => row in working(),
    pending: () => Object.keys(working()).length > 0,
    gone,
    run,
    load: (row, work) => attempt(row, work, false),
    async set(row, next, work, confirm) {
      if (row in untracked(working)) return false;
      const mine = { next };
      values.update((all) => ({ ...all, [row]: mine }));
      // 期间又改了一次时，留着后一次的值。
      const drop = () => {
        if (untracked(values)[row] === mine) values.update((all) => without(all, row));
      };
      const ok = await run(row, work);
      if (!ok) drop();
      else if (confirm === undefined) setTimeout(drop, CONFIRM_MS);
      else void confirm().then(drop);
      return ok;
    },
  };
}
