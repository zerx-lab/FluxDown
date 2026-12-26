// 浏览器标识的预设与取值检查，全局与按网站的设置共用。
import type { JsonValue } from "../../../shared/protocol";
import { UA_PRESETS } from "../../../shared/settings";
import type { SettingsAccess } from "../../../store";

/** 控制字符不能放进请求头；制表符除外。 */
// biome-ignore lint/suspicious/noControlCharactersInRegex: 就是要找出控制字符
export const CONTROL = /[\u0000-\u0008\u000a-\u001f\u007f]/;

interface Preset {
  name: string;
  value: string;
}

/** 内置的浏览器标识加上用户在主机上保存过的预设。 */
export function presets(settings: SettingsAccess): Preset[] {
  const saved: JsonValue = settings.value("download.user_agent_presets");
  const own = (Array.isArray(saved) ? saved : []).flatMap((entry): Preset[] => {
    const { name, value } = (entry ?? {}) as Partial<Record<"name" | "value", unknown>>;
    return typeof name === "string" && typeof value === "string" && name.trim() !== "" && value.trim() !== ""
      ? [{ name: name.trim(), value: value.trim() }]
      : [];
  });
  const known = new Set<string>();
  return [...UA_PRESETS.map(({ label, value }) => ({ name: label, value })), ...own].filter(({ value }) => {
    if (known.has(value)) return false;
    known.add(value);
    return true;
  });
}
