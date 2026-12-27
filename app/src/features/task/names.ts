// 文件名与扩展名分开改。拿不准时整个当作主名，不猜。
import { fileKindOf } from "../../shared/files";
import { downloadFileName, parseEntries } from "../../shared/links";

export interface NameParts {
  stem: string;
  /** 不含点；没有时为空串。 */
  extension: string;
}

/** 更长的后缀只有认识的类型才算扩展名，「会议纪要.finalversion」不拆。 */
const PLAIN_LENGTH = 5;

export function splitFileName(name: string): NameParts {
  const whole = { stem: name, extension: "" };
  const suffix = /\.([a-z0-9]{1,10})$/i.exec(name);
  // `.gitignore` 没有扩展名；只有数字的后缀是版本号或分卷号。
  if (suffix === null || suffix.index === 0 || !/[a-z]/i.test(suffix[1]!)) return whole;
  if (suffix[1]!.length > PLAIN_LENGTH && fileKindOf(name) === "other") return whole;
  const stem = name.slice(0, suffix.index);
  const tar = /\.tar$/i.exec(stem);
  if (tar !== null && tar.index > 0) return { stem: stem.slice(0, tar.index), extension: name.slice(tar.index + 1) };
  return { stem, extension: suffix[1]! };
}

export function joinFileName(parts: NameParts): string {
  const stem = parts.stem.trim();
  const extension = parts.extension.trim().replace(/^\.+/, "");
  return stem === "" || extension === "" ? stem : `${stem}.${extension}`;
}

/** 没有手动改名时会用的名字：服务器给出的优先，其次取自链接；都没有时为空串。 */
export function automaticName(url: string, probed: string): string {
  const entries = parseEntries(url, false);
  const entry = entries[0];
  if (entry === undefined) return probed;
  return downloadFileName([entry], null, "", { url: entry.url, fileName: probed }).value;
}
