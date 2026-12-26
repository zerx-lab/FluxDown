// P2P 设置里数值的单位。
import { t } from "../../../i18n";
import { byteUnit } from "../../../shared/files";
import type { NumberUnit } from "../../../ui";

/** 按字节存的速度。 */
export const speedUnits = (): NumberUnit[] => [
  { key: "mb", label: `${byteUnit(2)}/s`, factor: 1024 * 1024 },
  { key: "kb", label: `${byteUnit(1)}/s`, factor: 1024 },
];

/** 按分钟存的时长。 */
export const durationUnits = (): NumberUnit[] => [
  { key: "hours", label: t("timeUnitHours"), factor: 60 },
  { key: "minutes", label: t("timeUnitMinutes"), factor: 1 },
  { key: "days", label: t("timeUnitDays"), factor: 1440 },
];

/** 只有一个单位，写在数字后面。 */
export const suffix = (label: string, decimals?: number): NumberUnit[] => [{ key: "unit", label, factor: 1, decimals }];
