// 编辑区里的解析与判断（纯函数）。
import { isBtUrl } from "../../shared/downloads";
import { TASK_STATUS, type TaskDto } from "../../shared/protocol";

/** 任务自己的下载限速（字节 / 秒），0 为不限。种子任务的限速另存一处，保存时两处一起写。 */
export const downloadLimitOf = (task: Pick<TaskDto, "url" | "btDownloadLimitBps" | "properties">): number =>
  Math.max(0, isBtUrl(task.url) ? task.btDownloadLimitBps : (task.properties?.downloadLimitBps ?? 0));

/** 录制存好之前主机不接受任何属性修改，重试也不会成功；与 Web 的 `canEditTaskProperties` 一致。 */
export const isOpenRecording = (task: Pick<TaskDto, "recordFlv" | "status">): boolean =>
  task.recordFlv === true && task.status !== TASK_STATUS.completed;

/** 还没到的时刻（Unix 秒）；已经过去时为 0。 */
export const upcoming = (at: number): number => (at * 1000 > Date.now() ? at : 0);

/** 还没到的计划开始时间（Unix 秒）；没有或已经过去时为 0。 */
export const startsAt = (properties: TaskDto["properties"]): number => upcoming(properties?.scheduledAt ?? 0);

/** 从 `now` 往后第一个 `hour` 点整。 */
export function nextAt(now: Date, hour: number): Date {
  const today = new Date(now.getFullYear(), now.getMonth(), now.getDate(), hour);
  return today > now ? today : new Date(now.getFullYear(), now.getMonth(), now.getDate() + 1, hour);
}

/** 协议按 KiB 存限速；不足 1 KiB 的按 1 KiB 算，不会变成不限。 */
export const limitToKib = (bytesPerSecond: number): number => Math.ceil(Math.max(0, bytesPerSecond) / 1024);

const HEADER_NAME = /^[!#$%&'*+\-.^_`|~0-9a-z]+$/i;
/** 除制表符外的控制字符；其他字符（如中文）主机都接受。 */
const CONTROL = /[^\P{Cc}\t]/u;

export type ParsedHeaders = { headers: Record<string, string> } | { badLine: number };

/** 每行一条「名称: 值」；写错或重复时给出行号（从 1 数）。 */
export function parseHeaders(text: string): ParsedHeaders {
  const headers: Record<string, string> = {};
  const seen = new Set<string>();
  const lines = text.split(/\r?\n/);
  for (const [index, line] of lines.entries()) {
    if (line.trim() === "") continue;
    const colon = line.indexOf(":");
    const name = line.slice(0, Math.max(0, colon)).trim();
    const value = line.slice(colon + 1).trim();
    const key = name.toLowerCase();
    if (!HEADER_NAME.test(name) || CONTROL.test(value) || seen.has(key)) return { badLine: index + 1 };
    seen.add(key);
    headers[name] = value;
  }
  return { headers };
}

export const headerLines = (headers: Readonly<Record<string, string>>): string =>
  Object.entries(headers)
    .map(([name, value]) => `${name}: ${value}`)
    .join("\n");

/** 请求头的名字里有这些词时，值多半是登录信息，如 `Authorization`、`X-Auth-Token`。 */
const LOGIN_HEADER = /auth|cookie|token|secret|session|passw|api[-_]?key/i;
/** 主机不送回登录信息，用它代替。 */
const MASKED = "********";

/** 请求头里有没有写明的登录信息。逐行看：别的行写错了也认得出。 */
export const hasLoginHeader = (text: string): boolean =>
  text.split("\n").some((line) => {
    const colon = line.indexOf(":");
    const value = line.slice(colon + 1).trim();
    return colon > 0 && LOGIN_HEADER.test(line.slice(0, colon)) && value !== "" && value !== MASKED;
  });

/** 逗号、顿号、分号或换行分开的标签，去掉空白与重复。 */
export function parseTags(text: string): string[] {
  const tags = text.split(/[,，、;；\n]/).map((tag) => tag.trim());
  return [...new Set(tags.filter((tag) => tag !== ""))];
}

/** 长链接只留两头，中间省略；完整内容靠复制。 */
export function shorten(text: string, limit = 120): string {
  // 按字符数，不按编码单元：表情等占两个单元的字不会被切成半个。
  const characters = [...text];
  if (characters.length <= limit) return text;
  const tail = Math.floor(limit / 3);
  return `${characters.slice(0, limit - tail - 1).join("")}…${characters.slice(-tail).join("")}`;
}

/** 提示条里的文件名：提示条最多三行，名字太长会把后面的话挤掉。 */
export const noticeName = (name: string): string => shorten(name, 24);

