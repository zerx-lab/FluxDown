// 目录给人看的写法。界面上显示目录都经过这里；存取、复制与提交仍用原路径。
import { type MessageKey, t } from "../i18n";

/** iPhone 与 iPad 上应用自己的文件夹。中间那段编号随每次安装变化。 */
const IOS_DOCUMENTS = /^.*\/Containers\/Data\/Application\/[^/]+\/Documents(?=\/|$)/;

/** 安卓上应用专属的目录，卸载时由系统一起删除。 */
const APP_STORAGE = /^\/storage\/emulated\/\d+\/Android\/data\/com\.fluxdown\.app\/files(?=\/|$)/;

/** 手机上的几处存储，先写的先认。电脑与 NAS 没有这些路径，目录原样显示。 */
const PLACES: readonly [RegExp, MessageKey][] = [
  [IOS_DOCUMENTS, "appTaskInFiles"],
  [APP_STORAGE, "mobileLocalFolderAppShort"],
  [/^\/storage\/emulated\/\d+(?=\/|$)/, "mobileLocalFolderInternal"],
  [/^\/storage\/[0-9A-F]{4}-[0-9A-F]{4}(?=\/|$)/i, "appFolderCard"],
];

/** iOS 的系统路径对人没有意义，也不能拿去别处用：不提供复制。 */
export const isAppFolder = (path: string): boolean => IOS_DOCUMENTS.test(path);

/** 在安卓的应用专属目录里。 */
export const inAppStorage = (path: string): boolean => APP_STORAGE.test(path);

/** 手机上的目录从存储的名称写起，如「内部存储 › Download」；其他目录原样，空串仍是空串。 */
export function folderName(path: string): string {
  for (const [root, name] of PLACES) {
    const found = root.exec(path);
    if (found === null) continue;
    const inside = path.slice(found[0].length).split("/").filter((part) => part !== "");
    return [t(name), ...inside].join(" › ");
  }
  return path;
}
