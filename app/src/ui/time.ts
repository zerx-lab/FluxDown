// 一天里的时刻，用当日第几分钟表示（纯函数）。

/** 还没有设过时从这里开始选。 */
export const FIRST_TIME = 22 * 60;

export const pad = (value: number): string => String(value).padStart(2, "0");

/** 当日分钟数 -> `HH:MM`；没有时刻为空串。 */
export const formatTime = (minutes: number | null): string =>
  minutes === null ? "" : `${pad(Math.floor(minutes / 60))}:${pad(minutes % 60)}`;

const MINUTE_STEP = 5;

/** 可选的分钟：每 5 分钟一个，外加当前值（别的客户端可能存了 07:03）。 */
export function minuteChoices(current: number): number[] {
  const choices = new Set([current % 60]);
  for (let minute = 0; minute < 60; minute += MINUTE_STEP) choices.add(minute);
  return [...choices].sort((a, b) => a - b);
}
