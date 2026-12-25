// 队列的说明文字。
import { untracked } from "nsh";
import { fmt, t, translate } from "../../i18n";
import { queueLabel } from "../../shared/downloads";
import type { QueueDto } from "../../shared/protocol";
import { hosts } from "../../store";
import type { QueueCount } from "../../store/queueIndex";
import { crossesMidnight, dayRuns, daysOf, EVERY_DAY, type Schedule } from "./model";

export const labelOf = (queue: Pick<QueueDto, "queueId" | "name">): string => queueLabel(translate, queue);

/** 当前主机的名称；请求期间可能换主机，所以在发出前取。 */
export const hostName = (): string => untracked(() => hosts.current().name);

/** 「一」到「日」，从周一开始。 */
export const dayNames = (): string[] => t("weekdaysShort").split(",");

export const weekday = (day: number): string => t("appQueueWeekday", { day: dayNames()[day] ?? "" });

export function daysText(mask: number): string {
  if (daysOf(mask) === EVERY_DAY) return t("queueScheduleEveryDay");
  const names = dayNames();
  const runs = dayRuns(mask).map(([first, last]) =>
    last - first > 1 ? `${names[first]}-${names[last]}` : names.slice(first, last + 1).join(", "),
  );
  return t("queueScheduleDaysSummary", { days: runs.join(", ") });
}

/** 停止时刻；在启动的次日时写明。 */
export const stopText = (schedule: Schedule): string =>
  crossesMidnight(schedule) ? t("appQueueNextDay", { time: schedule.scheduleStop }) : schedule.scheduleStop;

/** 如「每天 23:00 启动，次日 07:00 停止」；没有定时为空串。 */
export function scheduleText(schedule: Schedule): string {
  if (!schedule.scheduleEnabled) return "";
  const parts: string[] = [];
  if (schedule.scheduleStart) parts.push(t("appQueueStartsAt", { time: schedule.scheduleStart }));
  if (schedule.scheduleStop) parts.push(t("appQueueStopsAt", { time: stopText(schedule) }));
  return parts.length === 0 ? "" : `${daysText(schedule.scheduleDays)} ${parts.join(", ")}`;
}

/** 草稿的效果，写成一句话；只有一个时刻时说明另一头不会发生。没有时刻为空串。 */
export function effectText(schedule: Schedule): string {
  const { scheduleStart: start, scheduleStop: stop } = schedule;
  const days = daysText(schedule.scheduleDays);
  if (start === "" && stop === "") return "";
  if (stop === "") return t("appQueueEffectStartOnly", { days, start });
  // 同一时刻到点只会停止。
  if (start === "" || start === stop) return t("appQueueEffectStopOnly", { days, stop });
  return t("appQueueEffectBoth", { days, start, stop: stopText(schedule) });
}

/** 列表里的第二行：状态、任务数、限制与定时，只写有的。 */
export function summaryOf(queue: QueueDto, count: QueueCount | undefined): string {
  const parts = [t(queue.isRunning ? "queueRunningBadge" : "queueStoppedBadge")];
  if (count !== undefined && count.unfinished > 0) parts.push(t("appQueueUnfinished", { n: count.unfinished }));
  if (queue.maxConcurrent > 0) parts.push(t("queueSummaryConcurrent", { n: queue.maxConcurrent }));
  if (queue.speedLimitKbps > 0) parts.push(`↓ ${fmt.bytes(queue.speedLimitKbps * 1024)}/s`);
  const schedule = scheduleText(queue);
  if (schedule !== "") parts.push(schedule);
  return parts.join(" · ");
}
