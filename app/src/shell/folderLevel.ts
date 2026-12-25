// 逐级选目录时的一级。其他主机由它自己列出；这台手机（Android）由外壳列出，最上面一级是「存储位置」。
import { LOCAL_HOST_ID, native, type StorageInfo } from "../bridge";
import { inAppStorage } from "./folderName";
import type { FolderHost } from "./folderPicker";

/** 最上面一级：这台手机的「存储位置」。其他主机没有这一级，表示从它的默认保存目录开始。 */
export const TOP = "";

export interface FolderLevel {
  /** 实际列出的目录；「存储位置」为 `TOP`。 */
  path: string;
  /** 没有上一级时为 null。 */
  parent: string | null;
  dirs: readonly { name: string; path: string }[];
  /** 不是 `ok` 时列不出内容，也不能选。 */
  access: "ok" | "denied" | "needsAccess" | "protected";
  /** 只有「存储位置」有。 */
  storage: StorageInfo | null;
}

/** 从现在的目录开始。它还是应用专属目录时从「存储位置」开始：别的去处都在那里。 */
export const startFrom = ({ hostId }: FolderHost, dir: string): string => (hostId === LOCAL_HOST_ID && inAppStorage(dir) ? TOP : dir);

export async function loadLevel({ hostId, rpc }: FolderHost, path: string): Promise<FolderLevel> {
  if (hostId === LOCAL_HOST_ID) return phoneLevel(path);
  const found = await rpc.daemon.fs.list(path === TOP ? undefined : { path });
  return { path: found.path, parent: found.parent || null, dirs: found.dirs, access: found.denied ? "denied" : "ok", storage: null };
}

async function phoneLevel(path: string): Promise<FolderLevel> {
  if (path === TOP) return { path, parent: null, dirs: [], access: "ok", storage: await native.files.storage() };
  const found = await native.files.listDirectories({ path });
  // 存储的根目录没有上级；应用目录的上级受系统保护，进去什么也看不到。两者都回到「存储位置」。
  const climbs = found.parent !== null && inAppStorage(found.parent) === inAppStorage(found.path);
  return { path: found.path, parent: climbs ? found.parent : TOP, dirs: found.entries, access: found.access, storage: null };
}
