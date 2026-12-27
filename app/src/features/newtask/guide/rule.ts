// 要不要先请用户选一个保存位置。只看默认目录在哪里，与有没有任务无关：下载过不代表选过目录。
import { signal, untracked } from "nsh";
import { bridge, launch, LOCAL_HOST_ID, native, type StorageInfo } from "../../../bridge";
import { prefs } from "../../../store";
import { logFailure } from "../../../store/log";
import type { NewTaskForm } from "../form";

/** 选好了，或明确留用应用目录。键与旧版相同，升级后不再问一遍。 */
export const GUIDE_DONE = "mobile.android.downloadFolderGuideDone";
export const DEFAULT_DIR = "default_save_dir";

/** 应用专属目录与公共下载目录，只有外壳知道；问到之前不引导。 */
export const storage = signal<StorageInfo | null>(null);

export async function loadStorage(): Promise<void> {
  if (launch.platform !== "android" || untracked(() => storage() !== null || prefs.get(GUIDE_DONE, false))) return;
  try {
    storage.set(await native.files.storage());
  } catch (error) {
    logFailure(bridge, "files.storage", error);
  }
}

/** 引导首选的目录：公共下载目录里的 FluxDown，文件管理器看得到，卸载后文件还在。没有公共下载目录时为 null。 */
export function sharedDir(): string | null {
  const publicDir = storage()?.publicDir;
  return publicDir ? `${publicDir.replace(/\/+$/, "")}/FluxDown` : null;
}

/** 是不是应用专属的默认目录：卸载时由系统一起删除。 */
export function isAppDir(dir: string): boolean {
  const [given, own] = [dir, storage()?.defaultDir ?? ""].map((path) => path.trim().replace(/\/+$/, ""));
  return own !== "" && given === own;
}

/** 这次已经指定了目录时用不到默认目录，不问；与外壳免打扰建任务的规则相同。 */
export function needsFolderGuide(form: NewTaskForm): boolean {
  if (launch.platform !== "android" || prefs.get(GUIDE_DONE, false)) return false;
  const destination = form.destination();
  if (destination.kind !== "host" || destination.hostId !== LOCAL_HOST_ID || form.place().chosen) return false;
  return isAppDir(form.defaults()?.config[DEFAULT_DIR] ?? "");
}
