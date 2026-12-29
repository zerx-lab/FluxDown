// 选文件夹：都在 `FolderSheet` 里逐级浏览，只有 iPhone 用系统选择器。
// Android 不用系统选择器：它从 Android 11 起不让选「Download」与存储的根目录，有了「所有文件访问」也一样。
// 普通的设置行直接用 `FolderRow`；要和「最近用过」等入口合用时，用这里的 `useFolderPicker`。
import type { Signal } from "nsh";
import { computed, effect, signal, untracked } from "nsh";
import { type DirectoryCheck, isCancelled, launch, LOCAL_HOST_ID, native } from "../bridge";
import { t } from "../i18n";
import { session, type TargetSession } from "../store";
import { confirm } from "./confirm";
import { startFrom } from "./folderLevel";
import { reasonOf } from "./reasonOf";

/** 在哪台主机上选；`TargetSession` 可以直接传。 */
export type FolderHost = Pick<TargetSession, "hostId" | "rpc">;

export interface FolderPickerOptions {
  /** 现在的目录，从这里开始选；空串从主机的默认保存目录开始。 */
  value: () => string;
  /** 选好且能用时调用；取消或没选成时不调用。 */
  onPick: (path: string) => void;
  /** 在哪台主机上选，缺省（undefined）为当前主机。null 表示目标还没连上：打开时说明原因，不会改用当前主机。 */
  host?: () => FolderHost | null | undefined;
  /**
   * 正在确认本机目录能不能写入时为 true，系统选择器或授权说明开着时不算。
   * 给出后，几秒没有结果就放弃这次选择，免得等它的按钮一直不能按。
   */
  checking?: Signal<boolean>;
}

export interface FolderPicker {
  /** 打开系统选择器或 `FolderSheet`。 */
  open: () => void;
  /** 改用已知的目录，如最近用过的；本机先确认能写入。 */
  use: (path: string) => void;
  /** 系统选择器开着，或正在确认目录。 */
  busy: () => boolean;
  /** 没选成的原因，写在触发它的那一行；再次选择、目录或主机变化时清除。 */
  error: () => string | null;
  /** 正在逐级浏览的主机与起始目录，由 `FolderSheet` 读写。 */
  browsing: Signal<{ host: FolderHost; path: string } | null>;
}

/** 在组件体内调用，并在同一组件里放 `<FolderSheet picker={…} />`。 */
export function useFolderPicker(options: FolderPickerOptions): FolderPicker {
  const busy = signal(false);
  const error = signal<string | null>(null);
  const browsing: FolderPicker["browsing"] = signal(null);
  const host = (): FolderHost | null => {
    const given = options.host?.();
    return given === undefined ? { hostId: session.hostId(), rpc: session.rpc } : given;
  };

  const hostId = computed(() => host()?.hostId);
  const subject = computed(() => `${hostId()}\n${options.value()}`);
  effect(() => {
    subject();
    untracked(() => error.set(null));
  });
  effect(() => {
    hostId();
    untracked(() => browsing.set(null));
  });

  const run = async (pick: () => Promise<string>) => {
    if (untracked(busy)) return;
    busy.set(true);
    error.set(null);
    const from = untracked(hostId);
    try {
      const path = await pick();
      const problem = await localFolderProblem(path, options.checking);
      // 途中换了主机，这台手机的路径对它没有意义。
      if (untracked(hostId) !== from) return;
      if (problem === null) options.onPick(path);
      else error.set(problem);
    } catch (failure) {
      if (!isCancelled(failure)) error.set(reasonOf(failure));
    } finally {
      busy.set(false);
    }
  };
  const start = (remote: (target: FolderHost) => void, phone: (target: FolderHost) => void) => {
    const target = untracked(host);
    if (target === null) error.set(t("webLoginUnreachable"));
    else if (target.hostId === LOCAL_HOST_ID) phone(target);
    else remote(target);
  };
  const browse = (target: FolderHost) => {
    if (untracked(busy)) return;
    error.set(null);
    browsing.set({ host: target, path: startFrom(target, untracked(options.value)) });
  };

  return {
    open: () =>
      start(
        browse,
        launch.platform === "ios"
          ? () => void run(async () => (await native.files.pickDirectory({ initial: untracked(options.value) || undefined })).path)
          : browse,
      ),
    use: (path) =>
      start(
        () => options.onPick(path),
        () => void run(() => Promise.resolve(path)),
      ),
    busy,
    error,
    browsing,
  };
}

const CHECK_LIMIT_MS = 5000;

/** 在时限内确认目录，超时为 null；之后才到的结果不再使用。 */
async function checkInTime(path: string, checking: Signal<boolean>): Promise<DirectoryCheck | null> {
  let expire = (_: null): void => {};
  const late = new Promise<null>((resolve) => (expire = resolve));
  const timer = setTimeout(() => expire(null), CHECK_LIMIT_MS);
  checking.set(true);
  try {
    return await Promise.race([native.files.checkDirectory({ path }), late]);
  } finally {
    clearTimeout(timer);
    checking.set(false);
  }
}

/** Android 11 起要在系统设置里打开「所有文件访问」，之前是询问存储权限。 */
export const asksAllFiles = (): boolean => (launch.apiLevel ?? 0) >= 30;

/** 本机目录不能保存的原因；能写入时为 null。缺少系统权限时先请用户授权。`checking` 同 `FolderPickerOptions`。 */
export async function localFolderProblem(path: string, checking?: Signal<boolean>): Promise<string | null> {
  const check = () => (checking === undefined ? native.files.checkDirectory({ path }) : checkInTime(path, checking));
  const found = await check();
  if (found === null) return t("appNewFolderSlow");
  const { writable, needsAccess } = found;
  if (!needsAccess) return writable ? null : t("appFolderNotWritable");
  const choice = await confirm({
    title: t(asksAllFiles() ? "mobileAllFilesTitle" : "mobileStoragePermTitle"),
    message: t(asksAllFiles() ? "mobileAllFilesDesc" : "mobileStoragePermDesc"),
    actions: [{ id: "grant", label: t("mobileGoGrant") }],
  });
  const granted = choice === "grant" && (await native.permission.request({ name: "allFiles" })).state === "granted";
  if (!granted) return t("appFolderNeedsAccess");
  const again = await check();
  if (again === null) return t("appNewFolderSlow");
  return again.writable ? null : t("appFolderNotWritable");
}
