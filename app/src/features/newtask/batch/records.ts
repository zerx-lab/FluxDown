// 批量添加的本机记录：界面重建或应用重启后靠它找回链接。明文保存，密码先去掉，Cookie 与请求头不进来。
import { untracked } from "nsh";
import type { ErrorReason } from "../../../shared/protocol";
import { prefs } from "../../../store";
import type { Draft } from "../draft";
import { type OptionId, withoutPasswords } from "../options/model";

const KEY = "ui.newtask_batches";
/** 字段含义变了就加一，旧记录不再读取。 */
const VERSION = 2;

/** 没有成功的原因，只留能写成文字的部分：原始消息里可能有地址。 */
export interface Failure {
  code: string;
  reason: ErrorReason | null;
}

export interface BatchRecord {
  /** 批次编号；`live` 时就是导入编号。 */
  id: string;
  hostId: string;
  total: number;
  /** 没有确认已添加的链接，写法同 `BatchLink.link`。 */
  links: readonly string[];
  /** `live`：可能还在进行，按编号到会话里找；`check`：要核对任务表；`missed`：确定没有添加。 */
  state: "live" | "check" | "missed";
  failure: Failure | null;
  /** 用户自己停下的。 */
  stopped: boolean;
  /** 提交时的去处与选项，已经去掉敏感内容；链接看 `links`。 */
  form: Omit<Draft, "files">;
  /** 填过、但没有存下来的选项。 */
  lost: readonly OptionId[];
}

export function readRecords(): readonly BatchRecord[] {
  const text = untracked(() => prefs.get(KEY, ""));
  if (text === "") return [];
  const saved = JSON.parse(text) as { version: number; batches: BatchRecord[] };
  return saved.version === VERSION ? saved.batches : [];
}

/** 记下一个批次，`null` 去掉它；落盘后返回。存不下时照常添加，只是重启后找不回。 */
export async function writeRecord(id: string, record: BatchRecord | null): Promise<void> {
  const batches = readRecords().filter((other) => other.id !== id);
  if (record !== null) batches.push({ ...record, links: record.links.map(withoutPasswords) });
  await prefs.save(KEY, batches.length === 0 ? null : JSON.stringify({ version: VERSION, batches }));
}
