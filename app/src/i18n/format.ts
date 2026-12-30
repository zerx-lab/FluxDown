// 数值与时间的显示。换算与 Web 共用；这里加上速度单位偏好与本地化时间。
import { formatBytes, formatDateTime } from "../shared/downloads";
import { setFileSizeUnitsSource } from "../shared/files";
import { prefs } from "../store/devicePrefs";
import { language, t } from "./dictionary";

/** 数值与单位分开，供大号数字配小号单位。 */
export interface Quantity {
  value: string;
  unit: string;
}

const BIT_UNITS = ["bps", "Kbps", "Mbps", "Gbps"] as const;
const MINUTE = 60;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;
/** 超过一周后相对时间不再直观，改显示日期。 */
const RELATIVE_LIMIT = 7 * DAY;

setFileSizeUnitsSource(() =>
  prefs.get("appearance.file_size_units", "legacy") === "iec" ? "iec" : "legacy",
);

/** 数值与单位之间用不换行空格，窄屏折行时不会拆成两行。 */
const NBSP = "\u00a0";
const glue = (text: string): string => text.replaceAll(" ", NBSP);

function split(text: string): Quantity {
  const [value = "", unit = ""] = text.split(" ");
  return { value, unit };
}

/** 比特按 1000 进制，最多一位小数，整数不带 `.0`（1 000 000 B/s = 8 Mbps）。 */
function bitRate(bytesPerSecond: number): Quantity {
  let value = bytesPerSecond * 8;
  let unit = 0;
  while (value >= 1000 && unit < BIT_UNITS.length - 1) {
    value /= 1000;
    unit += 1;
  }
  return { value: String(Math.round(value * 10) / 10), unit: BIT_UNITS[unit] ?? "bps" };
}

function speedParts(bytesPerSecond: number): Quantity {
  if (prefs.get("mobile.speed_unit", "bytes") === "bits") return bitRate(bytesPerSecond);
  const { value, unit } = split(formatBytes(bytesPerSecond));
  return { value, unit: `${unit}/s` };
}

/** 已用时长：不足 1 分钟显示秒，不足 1 小时显示分钟，其余为一位小数的小时。 */
function duration(seconds: number): string {
  if (seconds < MINUTE) return glue(t("etaSeconds", { n: Math.floor(seconds) }));
  if (seconds < HOUR) return glue(t("etaMinutes", { n: Math.floor(seconds / MINUTE) }));
  return glue(t("etaHours", { n: (seconds / HOUR).toFixed(1) }));
}


/** 按当前语言写日期。NSH 没有该语言的数据时会退回英文，改用 `YYYY-MM-DD`，不混入英文月份。 */
function date(unixSeconds: number, withYear = true): string {
  const tag = language();
  const format = new Intl.DateTimeFormat(tag, { year: withYear ? "numeric" : undefined, month: "short", day: "numeric" });
  const [primary = tag] = tag.split("-");
  if (!format.resolvedOptions().locale.startsWith(primary)) return formatDateTime(unixSeconds).slice(withYear ? 0 : 5, 10);
  return format.format(unixSeconds * 1000);
}

export const fmt = {
  bytes: (bytes: number): string => glue(formatBytes(bytes)),
  bytesParts: (bytes: number): Quantity => split(formatBytes(bytes)),
  /** 实时速度，单位跟随「速度单位」偏好；限速值与文件大小不用它。 */
  speed(bytesPerSecond: number): string {
    const { value, unit } = speedParts(bytesPerSecond);
    return `${value}${NBSP}${unit}`;
  },
  speedParts,
  duration,
  /** 剩余时间：同 `duration`，但超过 1 天只写「超过 1 天」，那时的估计已没有意义。 */
  eta: (seconds: number): string => (seconds > DAY ? t("appEtaOverDay") : duration(seconds)),
  /** `YYYY-MM-DD HH:MM:SS`；没有时间时为 `—`。 */
  dateTime: formatDateTime,
  date: (unixSeconds: number): string => date(unixSeconds),
  /** 列表行里的日期：今年的不写年份。 */
  shortDate: (unixSeconds: number, now: Date = new Date()): string =>
    date(unixSeconds, new Date(unixSeconds * 1000).getFullYear() !== now.getFullYear()),
  relative(unixSeconds: number, now: number = Date.now() / 1000): string {
    const elapsed = now - unixSeconds;
    if (elapsed >= RELATIVE_LIMIT) return date(unixSeconds);
    if (elapsed >= DAY) return t("mobileTimeDaysAgo", { n: Math.floor(elapsed / DAY) });
    if (elapsed >= HOUR) return t("mobileTimeHoursAgo", { n: Math.floor(elapsed / HOUR) });
    if (elapsed >= MINUTE) return t("mobileTimeMinutesAgo", { n: Math.floor(elapsed / MINUTE) });
    return t("mobileTimeJustNow");
  },
};
