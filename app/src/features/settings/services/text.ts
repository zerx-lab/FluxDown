// 设置页共用的文字：失败原因与枚举值。
import { translate } from "../../../i18n";
import { type PageHost, reasonOf } from "../../../shell";

/** 这个键最近一次没有保存成功的原因。 */
export function saveError(host: PageHost, name: string): string | null {
  const error = host.settings.error(name);
  return error === null ? null : reasonOf(error, host.name());
}

/** `delete_files` -> `DeleteFiles`，拼在词条前缀后面。 */
export const camel = (value: string): string =>
  value.replace(/(^|_)([a-z])/g, (_, __, letter: string) => letter.toUpperCase());

/** 枚举值的词条；没有对应词条时为 null。 */
export function wordOf(prefix: string, value: string): string | null {
  const key = prefix + camel(value);
  const text = translate(key);
  return text === key ? null : text;
}
