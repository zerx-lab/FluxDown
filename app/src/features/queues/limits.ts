// 队列「限制」一段的扩展点：只属于某个域的限制由它登记，没有登记就没有那一行。
import type { JSX } from "nsh";
import { byteUnit } from "../../shared/files";
import type { NumberUnit } from "../../ui";
import type { QueueSectionProps } from "./QueuePage";

/** 协议按 KB/s 存。 */
export const speedUnits = (): NumberUnit[] => [
  { key: "mb", label: `${byteUnit(2)}/s`, factor: 1024 },
  { key: "kb", label: `${byteUnit(1)}/s`, factor: 1 },
];

export interface QueueLimit {
  id: string;
  component: (props: QueueSectionProps) => JSX.Element;
}

const limits: QueueLimit[] = [];

/** 登记一行，排在下载限速之后。 */
export function registerQueueLimit(limit: QueueLimit): void {
  limits.push(limit);
}

export const queueLimits = (): readonly QueueLimit[] => limits;
