/**
 * 页面脚本的命名与指纹（纯函数）：扩展的注册对象与手机内置浏览器共用。
 */
import type { PageScriptIndexEntry } from "./model";

export const SCRIPT_ID_PREFIX = "fd.";

/** `fd.` + identity（`@` 换成 `.`）去掉前缀的部分。 */
export function pluginKey(identity: string): string {
  return identity.replaceAll("@", ".");
}

export function worldIdOf(identity: string): string {
  return `${SCRIPT_ID_PREFIX}${pluginKey(identity)}`;
}

export function registrationId(identity: string, scriptId: string): string {
  return `${worldIdOf(identity)}.${scriptId}`;
}

/** 注册 id 所属的插件 key（脚本 id 不含 `.`，取最后一个 `.` 之前）；非本扩展命名返回 null。 */
export function pluginKeyOfRegistration(regId: string): string | null {
  if (!regId.startsWith(SCRIPT_ID_PREFIX)) return null;
  const dot = regId.lastIndexOf(".");
  return dot > SCRIPT_ID_PREFIX.length - 1 ? regId.slice(SCRIPT_ID_PREFIX.length, dot) : null;
}

/** 元数据指纹：任何影响注册对象的字段变化都要重新注册（sha256 只覆盖源码）。 */
export function fingerprintOf(entry: PageScriptIndexEntry): string {
  return JSON.stringify([
    entry.sha256,
    entry.pluginVersion,
    entry.matches,
    entry.excludeMatches,
    entry.runAt,
    entry.world,
    entry.allFrames,
  ]);
}
